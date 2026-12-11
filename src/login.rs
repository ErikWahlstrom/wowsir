//! `wowsir login URL`: open a visible browser, let a human log in, save the
//! resulting cookies as a Playwright-compatible storageState file.

use crate::browser;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Keep only the fields CDP's Storage.setCookies and Playwright both accept.
pub fn clean_cookie(c: &Value) -> Value {
    let mut o = json!({
        "name": c["name"], "value": c["value"], "domain": c["domain"], "path": c["path"],
        "httpOnly": c["httpOnly"].as_bool().unwrap_or(false),
        "secure": c["secure"].as_bool().unwrap_or(false),
    });
    let expires = c["expires"].as_f64().unwrap_or(-1.0);
    o["expires"] = json!(if c["session"].as_bool() == Some(true) {
        -1.0
    } else {
        expires
    });
    if let Some(s) = c["sameSite"].as_str() {
        o["sameSite"] = json!(s);
    }
    o
}

/// Heuristic: does this URL look like a sign-in page?
pub fn looks_like_login(url: &str) -> bool {
    let u = url.to_lowercase();
    [
        "/login",
        "/signin",
        "/sign-in",
        "/oauth",
        "/authorize",
        "/auth/",
        "://auth.",
        "://login.",
        "://accounts.",
    ]
    .iter()
    .any(|k| u.contains(k))
}

pub fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or("")
        .to_string()
}

/// Where saved logins live. Every new session loads all of them.
pub fn auth_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("WOWSIR_AUTH_DIR") {
        return PathBuf::from(d);
    }
    crate::platform::home_dir().join(".wowsir").join("auth")
}

pub fn default_state_path(url: &str) -> PathBuf {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':'])
        .next()
        .unwrap_or("site")
        .to_string();
    auth_dir().join(format!("{host}.json"))
}

/// Copy cookies whose domain contains `matching` out of a running debug
/// browser (e.g. Chrome started with --remote-debugging-port=9222).
pub fn import_from(browser_url: &str, matching: &str, out: &Path) -> Result<(usize, Vec<String>)> {
    use std::io::{Read, Write};
    let hostport = browser_url
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let mut s = std::net::TcpStream::connect(hostport)
        .map_err(|e| anyhow!("cannot reach {browser_url}: {e}"))?;
    // Chrome's DevTools HTTP server keeps the socket open: read by Content-Length, not to EOF.
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        s,
        "GET /json/version HTTP/1.1\r\nHost: {hostport}\r\nConnection: close\r\n\r\n"
    )?;
    let mut buf = vec![];
    let mut chunk = [0u8; 4096];
    let body = loop {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            bail!("{browser_url} closed the connection without a reply");
        }
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).to_string();
        if let Some(i) = text.find("\r\n\r\n") {
            let len = text[..i]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if buf.len() >= i + 4 + len {
                break text[i + 4..i + 4 + len].to_string();
            }
        }
    };
    let body = body.as_str();
    let v: Value = serde_json::from_str(body)?;
    let ws_url = v["webSocketDebuggerUrl"]
        .as_str()
        .ok_or_else(|| anyhow!("no webSocketDebuggerUrl at {browser_url}"))?;
    let (mut ws, _) = tungstenite::connect(ws_url)?;
    ws.send(tungstenite::Message::Text(
        json!({"id": 1, "method": "Storage.getCookies", "params": {}}).to_string(),
    ))?;
    let cookies = loop {
        if let tungstenite::Message::Text(t) = ws.read()? {
            let m: Value = serde_json::from_str(&t)?;
            if m["id"] == 1 {
                break m["result"]["cookies"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
            }
        }
    };
    let _ = ws.close(None);
    let picked: Vec<Value> = cookies
        .iter()
        .filter(|c| c["domain"].as_str().is_some_and(|d| d.contains(matching)))
        .map(clean_cookie)
        .collect();
    let mut domains: Vec<String> = picked
        .iter()
        .filter_map(|c| c["domain"].as_str().map(String::from))
        .collect();
    domains.sort();
    domains.dedup();
    write_login(out, &json!({ "cookies": picked, "origins": [] }))?;
    Ok((picked.len(), domains))
}

/// Read a saved login or storage-state file; one encrypted by `write_login` is decrypted.
pub fn read_state(p: &Path) -> Result<Value> {
    let t = std::fs::read_to_string(p).map_err(|e| anyhow!("{}: {e}", p.display()))?;
    let v: Value = serde_json::from_str(&t).map_err(|e| anyhow!("{}: {e}", p.display()))?;
    let Some(enc) = v["wowsirProtected"].as_str() else {
        return Ok(v);
    };
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(enc)?;
    let plain = crate::platform::unprotect(&raw).map_err(|e| anyhow!("{}: {e}", p.display()))?;
    Ok(serde_json::from_slice(&plain)?)
}

/// Write a login. In the saved-logins folder on Windows it is encrypted for this Windows
/// user (DPAPI); elsewhere (or `--out` outside that folder, e.g. for Playwright) it is
/// plain storage-state JSON, readable only by its owner.
pub fn write_login(p: &Path, state: &Value) -> Result<()> {
    let body = serde_json::to_string_pretty(state)?;
    let in_auth_dir = p.parent().is_some_and(|d| d == auth_dir());
    let body = match crate::platform::protect(body.as_bytes()).filter(|_| in_auth_dir) {
        Some(enc) => {
            use base64::Engine;
            serde_json::to_string_pretty(&json!({
                "wowsirProtected": base64::engine::general_purpose::STANDARD.encode(enc?),
                "about": "a wowsir saved login, encrypted for this Windows user; `wowsir logout <site>` deletes it",
            }))?
        }
        None => body,
    };
    write_private(p, &body)
}

/// `login --keep 8h`: "30m", "8h", "2d", "90s" → seconds.
pub fn parse_keep(s: &str) -> Result<u64> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = n
        .parse()
        .map_err(|_| anyhow!("--keep takes a time like 30m, 8h or 2d (got '{s}')"))?;
    let mult = match unit {
        "s" => 1,
        "m" | "min" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => bail!("--keep takes a time like 30m, 8h or 2d (got '{s}')"),
    };
    Ok(n * mult)
}

/// Delete saved logins whose `login --keep` time is up. Returns their names.
pub fn purge_kept() -> Vec<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut gone = vec![];
    let Ok(rd) = std::fs::read_dir(auth_dir()) else {
        return gone;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(v) = read_state(&p) else { continue };
        if v["wowsir"]["deleteAfter"]
            .as_u64()
            .is_some_and(|t| t <= now)
            && std::fs::remove_file(&p).is_ok()
        {
            gone.push(
                p.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
            );
        }
    }
    gone
}

pub fn write_private(path: &Path, body: &str) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, body)?;
    crate::platform::make_private(path)?;
    Ok(())
}

pub async fn run(url: &str, out: &Path, timeout: Duration, keep: Option<u64>) -> Result<usize> {
    // WOWSIR_LOGIN_HEADLESS: for tests (no one to sign in, the page signs itself in)
    let b = browser::start(std::env::var_os("WOWSIR_LOGIN_HEADLESS").is_none()).await?;
    let cdp = b.cdp.clone();
    cdp.call(None, "Target.createTarget", json!({ "url": url }))
        .await?;
    let home_host = host_of(url);
    eprintln!(
        "A browser window is open at {url}.\nSign in there, all the way (codes and prompts too). The window closes by itself once {url}\nopens signed in (or close it yourself when done). The login is saved to {}.",
        out.display()
    );

    let start = Instant::now();
    let mut last: Vec<Value> = vec![];
    let mut seen_page = false;
    let mut seen_login = false;
    // the pages the window went through, shown when it closes
    let mut trail: Vec<String> = vec![];
    // a second, hidden browser that tries the login before it is saved
    let mut checker: Option<browser::Browser> = None;
    // the window URL last checked, and when, and the last reason it was not signed in
    let mut checked: Option<(String, Instant)> = None;
    let mut not_yet: Option<String> = None;
    let bare = |u: &str| u.split(['?', '#']).next().unwrap_or(u).to_string();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        // snapshot cookies continuously: on some platforms the browser exits with its last window
        if let Ok(r) = cdp.call(None, "Storage.getCookies", json!({})).await {
            if let Some(a) = r["cookies"].as_array() {
                last = a.iter().map(clean_cookie).collect();
            }
        }
        let urls: Vec<String> = match cdp.call(None, "Target.getTargets", json!({})).await {
            Ok(r) => r["targetInfos"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|t| t["type"] == "page")
                        .filter_map(|t| t["url"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            Err(_) => vec![], // browser gone
        };
        if !urls.is_empty() {
            seen_page = true;
        }
        for u in &urls {
            if trail.last() != Some(u) && !u.starts_with("about:") {
                trail.push(u.clone());
            }
        }
        if urls.iter().any(|u| looks_like_login(u)) {
            seen_login = true;
        }
        let closed = seen_page && urls.is_empty();
        // Maybe done: went through a sign-in page and the site loaded again (any method: BankID,
        // Entra, e-mail...), with the auth response (?code= / #code=) consumed by the app.
        // A two-step sign-in can show its code page on the site's own host, so that alone is no
        // proof: open the URL with these cookies in a hidden browser first (`check`).
        let home = urls.iter().find(|u| {
            host_of(u) == home_host
                && !looks_like_login(u)
                && !u.contains("code=")
                && !u.contains("id_token=")
        });
        let due = match (home, &checked) {
            (Some(h), Some((c, t))) => bare(h) != *c || t.elapsed() > Duration::from_secs(10),
            (Some(_), None) => true,
            _ => false,
        };
        if (seen_login && due) || closed {
            if !closed {
                // let tokens/cookies land (MSAL writes storage after redirect)
                tokio::time::sleep(Duration::from_millis(1500)).await;
                if let Ok(r) = cdp.call(None, "Storage.getCookies", json!({})).await {
                    if let Some(a) = r["cookies"].as_array() {
                        last = a.iter().map(clean_cookie).collect();
                    }
                }
            }
            let origins: Vec<Value> = if closed {
                vec![]
            } else {
                capture_storage(&cdp, &home_host)
                    .await
                    .into_iter()
                    .collect()
            };
            checked = home.map(|h| (bare(h), Instant::now()));
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut state = json!({
                "cookies": last,
                "origins": origins,
                "wowsir": { "loginUrl": url, "savedAt": now }
            });
            if let Some(k) = keep {
                state["wowsir"]["deleteAfter"] = json!(now + k);
            }
            if checker.is_none() {
                checker = Some(browser::start(false).await?);
            }
            // started at a sign-in URL: try the page the window landed on instead
            let target = if looks_like_login(url) {
                home.cloned().or_else(|| {
                    trail
                        .iter()
                        .rev()
                        .find(|t| host_of(t) == home_host && !looks_like_login(t))
                        .cloned()
                })
            } else {
                Some(url.to_string())
            };
            let why = match &target {
                Some(t) => check(&checker.as_ref().unwrap().cdp, t, &state, &trail).await,
                None => Some(format!(
                    "the window never left the sign-in pages ({})",
                    bare(trail.last().map_or(url, |s| s))
                )),
            };
            match why {
                None => {
                    let shown: Vec<String> = trail.iter().rev().take(8).rev().map(|u| bare(u)).collect();
                    eprintln!(
                        "Signed in: {url} opens signed in with these cookies{}.\nPages seen: {}",
                        if closed { "" } else { ", so the window closed" },
                        shown.join(" → ")
                    );
                    write_login(out, &state)?;
                    drop(b); // closes the window
                    return Ok(last.len());
                }
                Some(why) if closed => bail!(
                    "login incomplete: {why}. Nothing was saved. Run `wowsir login {url}` again and finish every step (codes, prompts) before closing the window"
                ),
                Some(why) => {
                    if not_yet.as_deref() != Some(why.as_str()) {
                        eprintln!("Not signed in yet ({why}): the window stays open until the sign-in is finished.");
                        not_yet = Some(why);
                    }
                }
            }
        }
        if start.elapsed() > timeout {
            bail!(
                "login incomplete: timed out after {}s{}. Nothing was saved",
                timeout.as_secs(),
                not_yet.map(|w| format!(" ({w})")).unwrap_or_default()
            );
        }
    }
}

/// Open `url` in a fresh context of the hidden `checker` browser with only this login
/// loaded. None = signed in; Some(reason) = it ended on a sign-in page.
async fn check(
    checker: &std::sync::Arc<crate::cdp::Cdp>,
    url: &str,
    state: &Value,
    trail: &[String],
) -> Option<String> {
    let tmp = std::env::temp_dir().join(format!("wowsir-login-check-{}.json", std::process::id()));
    if let Err(e) = write_private(&tmp, &state.to_string()) {
        return Some(format!("could not check the login: {e}"));
    }
    let r = async {
        let mut s = crate::session::Session::create(checker.clone(), "login-check").await?;
        let res = async {
            s.load_state(&tmp).await?;
            let ctx = crate::commands::Ctx {
                cwd: std::env::temp_dir(),
                quiet: true,
                full_after: false,
                timeout: Some(Duration::from_secs(30)),
                strict_targets: false,
                verbose: false,
            };
            let o = s.exec(&["open".to_string(), url.to_string()], &ctx).await;
            if !o.ok {
                return Ok(Some(format!("opening {url} failed: {}", o.text)));
            }
            // a page that sends a signed-out visitor away with script does so right after loading
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let v = s.js("({url: location.href, form: !!Array.from(document.querySelectorAll('input[type=password], input[autocomplete=one-time-code]')).find(e => e.getClientRects().length)})").await?;
            let at = v["url"].as_str().unwrap_or("").to_string();
            let short = at.split(['?', '#']).next().unwrap_or(&at).to_string();
            // a host the window passed while on a sign-in page (the identity provider)
            let idp = trail.iter().any(|t| looks_like_login(t) && host_of(t) == host_of(&at) && host_of(&at) != host_of(url));
            Ok::<_, anyhow::Error>(if looks_like_login(&at) || idp {
                Some(format!("with these cookies {url} still goes to the sign-in page {short}"))
            } else if v["form"] == true {
                Some(format!("with these cookies {url} still asks for a password or code ({short})"))
            } else {
                None
            })
        }
        .await;
        s.close().await;
        res
    }
    .await;
    let _ = std::fs::remove_file(&tmp);
    r.unwrap_or_else(|e| Some(format!("could not check the login: {e}")))
}

/// localStorage + sessionStorage of the first page on `host` (SPA logins such as MSAL/Entra keep tokens there).
async fn capture_storage(cdp: &std::sync::Arc<crate::cdp::Cdp>, host: &str) -> Option<Value> {
    let targets = cdp.call(None, "Target.getTargets", json!({})).await.ok()?;
    let t = targets["targetInfos"]
        .as_array()?
        .iter()
        .find(|t| t["type"] == "page" && t["url"].as_str().is_some_and(|u| host_of(u) == host))?
        .clone();
    let sid = cdp
        .call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": t["targetId"], "flatten": true }),
        )
        .await
        .ok()?["sessionId"]
        .as_str()?
        .to_string();
    let expr = "JSON.stringify({origin: location.origin, localStorage: Object.entries(localStorage).map(([name,value])=>({name,value})), sessionStorage: Object.entries(sessionStorage).map(([name,value])=>({name,value}))})";
    let r = cdp
        .call(
            Some(&sid),
            "Runtime.evaluate",
            json!({ "expression": expr, "returnByValue": true }),
        )
        .await
        .ok()?;
    let v: Value = serde_json::from_str(r["result"]["value"].as_str()?).ok()?;
    let empty = v["localStorage"].as_array().is_none_or(|a| a.is_empty())
        && v["sessionStorage"].as_array().is_none_or(|a| a.is_empty());
    if empty {
        None
    } else {
        Some(v)
    }
}

/// Delete the saved login matching `what` (file name, or a host/URL whose cookies it holds).
/// Returns (file, cookie domains, storage origins) so running sessions can be wiped too.
pub fn forget(what: &str) -> Result<(PathBuf, Vec<String>, Vec<String>)> {
    let host = host_of(what);
    let host = if host.is_empty() {
        what.to_string()
    } else {
        host
    };
    let mut matches = vec![];
    for e in std::fs::read_dir(auth_dir())?.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let name = p
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let v = read_state(&p)?;
        let domains: Vec<String> = v["cookies"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| c["domain"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let hit = name == what
            || name.contains(what)
            || domains.iter().any(|d| {
                let d = d.trim_start_matches('.');
                host == d || host.ends_with(&format!(".{d}"))
            });
        if hit {
            let origins = v["origins"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|o| o["origin"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let mut ds = domains.clone();
            ds.sort();
            ds.dedup();
            matches.push((p, ds, origins));
        }
    }
    match matches.len() {
        0 => bail!(
            "no saved login matches '{what}' (saved: {})",
            saved_logins()
                .iter()
                .map(|l| l.0.clone())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        1 => {
            let m = matches.remove(0);
            std::fs::remove_file(&m.0)?;
            Ok(m)
        }
        _ => bail!(
            "'{what}' matches several saved logins: {}",
            matches
                .iter()
                .map(|m| m
                    .0
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Saved logins: (name, earliest cookie expiry (unix secs, None = session-only), login URL)
pub fn saved_logins() -> Vec<(String, Option<f64>, Option<String>)> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(auth_dir()) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(v) = read_state(&p) else {
            continue;
        };
        let exp = v["cookies"].as_array().and_then(|a| {
            a.iter()
                .filter_map(|c| c["expires"].as_f64())
                .filter(|e| *e > 0.0)
                .fold(None, |m: Option<f64>, e| Some(m.map_or(e, |m| m.min(e))))
        });
        let name = p
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        out.push((
            name,
            exp,
            v["wowsir"]["loginUrl"].as_str().map(String::from),
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
