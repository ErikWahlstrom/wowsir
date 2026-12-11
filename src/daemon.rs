//! Background daemon: owns one Chromium process; each named session is an
//! isolated browser context inside it (new session ≈ 10ms, not a new browser).

use crate::browser::{self, Browser};
use crate::commands::Ctx;
use crate::session::{Session, TabEvent};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("WOWSIR_HOME") {
        return PathBuf::from(d);
    }
    crate::platform::runtime_dir()
}

/// Where the daemon listens (unix socket path or Windows named pipe).
pub fn endpoint() -> String {
    crate::platform::endpoint(&dir())
}

#[derive(Deserialize, Serialize, Default, Clone)]
pub struct Req {
    pub session: String,
    pub cmd: Vec<String>,
    #[serde(default)]
    pub batch: Option<Vec<(usize, Vec<String>)>>,
    pub cwd: String,
    #[serde(default)]
    pub quiet: bool,
    #[serde(default)]
    pub full_after: bool,
    #[serde(default)]
    pub headed: bool,
    #[serde(default)]
    pub timeout: Option<u64>,
    /// don't load saved logins into a newly created session
    #[serde(default)]
    pub no_auth: bool,
    /// `run FILE`: a test, where a target matching several elements fails the step
    #[serde(default)]
    pub strict_targets: bool,
    /// `run`: print every step's full output (what changed, warnings), as single commands do.
    /// On for steps piped in (`run -`) and with `run --show`.
    #[serde(default)]
    pub show: bool,
    /// --verbose: list each write read-only blocked instead of one summary line
    #[serde(default)]
    pub verbose: bool,
    /// the client's build_id(): a daemon started from another build says so
    #[serde(default)]
    pub build: String,
}

/// Identifies the installed binary (mtime + size), so a daemon left running
/// across an upgrade can tell that it is out of date.
pub fn build_id() -> String {
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|m| {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{t}-{}", m.len())
        })
        .unwrap_or_default()
}

#[derive(Deserialize, Serialize, Default)]
pub struct Resp {
    pub out: String,
    pub code: i32,
    /// notes about wowsir itself (stale daemon, no daemon): printed to stderr, so stdout
    /// holds only the command's result (`eval` output stays parseable)
    #[serde(default)]
    pub note: String,
}

/// A session's queue of tab opened/closed events, filled by the browser-level event loop.
type TabQueue = (
    Arc<std::sync::Mutex<Vec<TabEvent>>>,
    Arc<crate::session::PopupGuard>,
);

struct Daemon {
    /// [hidden, visible]: each starts when a session first needs it, so a session can get a
    /// window (--headed) without ending the others
    browsers: [Mutex<Option<Browser>>; 2],
    sessions: Mutex<HashMap<String, Arc<Mutex<Session>>>>,
    /// new sessions get a window (the daemon was started with --headed / WOWSIR_HEADED)
    headed: bool,
    /// browserContextId -> that session's tab event queue
    contexts: Arc<std::sync::Mutex<HashMap<String, TabQueue>>>,
    last_used: std::sync::Mutex<Instant>,
    build: String,
    /// sessions already told that the daemon is older than the client
    warned: std::sync::Mutex<std::collections::HashSet<String>>,
}

pub async fn run(headed: bool) -> Result<()> {
    let d = dir();
    std::fs::create_dir_all(&d)?;
    // single-instance lock
    let Some(lock) = crate::platform::try_lock(&d.join("daemon.lock")) else {
        return Ok(()); // another daemon is starting/running
    };
    let mut listener = crate::platform::Listener::bind(&endpoint())?;

    let daemon = Arc::new(Daemon::new(headed));
    // warm the browser immediately; the first command is already on its way
    {
        let d2 = daemon.clone();
        tokio::spawn(async move {
            let _ = d2.ensure_browser(headed).await;
        });
    }
    // idle shutdown
    {
        let d2 = daemon.clone();
        let idle = Duration::from_secs(
            std::env::var("WOWSIR_IDLE_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30 * 60),
        );
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                if d2.last_used.lock().unwrap().elapsed() > idle {
                    d2.shutdown().await;
                }
            }
        });
    }
    std::mem::forget(lock); // keep the lock for the life of the process
    loop {
        let stream = listener.accept().await?;
        let d2 = daemon.clone();
        tokio::spawn(async move {
            let _ = d2.handle(stream).await;
        });
    }
}

/// One command without a daemon, for sandboxes that forbid local sockets: this
/// process launches its own browser, runs `req` and closes it again.
pub async fn run_once(req: Req) -> Resp {
    match req.cmd.first().map(|s| s.as_str()).unwrap_or("") {
        "stop" | "quit" | "sessions" | "close" | "status" | "auth-reload" | "auth-forget" => {
            return Resp {
                out: "no daemon running (each command runs in its own browser here)".into(),
                code: 0,
                ..Default::default()
            }
        }
        _ => {}
    }
    let d = Daemon::new(req.headed);
    let resp = d.process(req).await;
    for (_, s) in d.sessions.lock().await.drain() {
        s.lock().await.close().await;
    }
    for b in &d.browsers {
        drop(b.lock().await.take());
    }
    resp
}

impl Daemon {
    fn new(headed: bool) -> Daemon {
        Daemon {
            browsers: [Mutex::new(None), Mutex::new(None)],
            sessions: Mutex::new(HashMap::new()),
            headed,
            contexts: Arc::new(std::sync::Mutex::new(HashMap::new())),
            last_used: std::sync::Mutex::new(Instant::now()),
            build: build_id(),
            warned: Default::default(),
        }
    }

    async fn shutdown(&self) -> ! {
        for (_, s) in self.sessions.lock().await.drain() {
            s.lock().await.close().await;
        }
        for b in &self.browsers {
            drop(b.lock().await.take());
        }
        crate::platform::remove_endpoint(&endpoint());
        std::process::exit(0);
    }

    async fn ensure_browser(&self, headed: bool) -> Result<Arc<crate::cdp::Cdp>> {
        let mut b = self.browsers[headed as usize].lock().await;
        let dead = match b.as_mut() {
            Some(br) => br.child.try_wait().ok().flatten().is_some(),
            None => true,
        };
        if dead {
            // the sessions that lived in it are gone with it (e.g. its window was closed)
            let mut sessions = self.sessions.lock().await;
            let mut gone = vec![];
            for (name, s) in sessions.iter() {
                if s.lock().await.headed == headed {
                    gone.push(name.clone());
                }
            }
            for name in gone {
                sessions.remove(&name);
            }
            drop(sessions);
            *b = None;
            let br = browser::start(headed).await?;
            // follow pages the sites open (popups, target=_blank) and close
            let mut rx = br.cdp.subscribe("");
            let contexts = self.contexts.clone();
            let cdp = br.cdp.clone();
            tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    let p = &ev.params;
                    match ev.method.as_str() {
                        "Target.targetCreated" if p["targetInfo"]["type"] == "page" => {
                            let ctx = p["targetInfo"]["browserContextId"].as_str().unwrap_or("");
                            if let Some((q, _)) = contexts.lock().unwrap().get(ctx) {
                                q.lock().unwrap().push(TabEvent::Created {
                                    target: p["targetInfo"]["targetId"]
                                        .as_str()
                                        .unwrap_or("")
                                        .to_string(),
                                    url: p["targetInfo"]["url"].as_str().unwrap_or("").to_string(),
                                });
                            }
                        }
                        "Target.targetDestroyed" => {
                            let id = p["targetId"].as_str().unwrap_or("").to_string();
                            for (q, _) in contexts.lock().unwrap().values() {
                                q.lock().unwrap().push(TabEvent::Destroyed(id.clone()));
                            }
                        }
                        // a new page, paused before it runs: guard it if its session is read-only
                        "Target.attachedToTarget"
                            if p["waitingForDebugger"] == true
                                && p["targetInfo"]["type"] == "page" =>
                        {
                            let ctx = p["targetInfo"]["browserContextId"].as_str().unwrap_or("");
                            let guard = contexts.lock().unwrap().get(ctx).map(|(_, g)| g.clone());
                            tokio::spawn(crate::session::new_page_paused(
                                cdp.clone(),
                                p["sessionId"].as_str().unwrap_or("").to_string(),
                                p["targetInfo"]["targetId"]
                                    .as_str()
                                    .unwrap_or("")
                                    .to_string(),
                                guard,
                            ));
                        }
                        _ => {}
                    }
                }
            });
            let _ = br
                .cdp
                .call(
                    None,
                    "Target.setDiscoverTargets",
                    serde_json::json!({"discover": true}),
                )
                .await;
            // new pages wait for us before running anything (see PopupGuard)
            let _ = br
                .cdp
                .call(
                    None,
                    "Target.setAutoAttach",
                    serde_json::json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true,
                                        "filter": [{ "type": "page" }, { "exclude": true }] }),
                )
                .await;
            *b = Some(br);
        }
        Ok(b.as_ref().unwrap().cdp.clone())
    }

    /// The session `name`, created in the hidden or the visible browser. Asking for a window
    /// (`headed`) for a session that lives in the hidden one moves it there: cookies and the
    /// current page carry over (what's typed into the page does not). Returns a note then.
    async fn session(
        &self,
        name: &str,
        no_auth: bool,
        headed: bool,
    ) -> Result<(Arc<Mutex<Session>>, Option<String>)> {
        let existing = self.sessions.lock().await.get(name).cloned();
        let mut carry = None;
        if let Some(s) = existing {
            if !headed || s.lock().await.headed {
                return Ok((s, None));
            }
            // move it to a window
            let old = s.lock().await;
            let cookies = old
                .storage("Storage.getCookies", serde_json::json!({}))
                .await
                .ok()
                .and_then(|r| r["cookies"].as_array().cloned())
                .unwrap_or_default();
            carry = Some((cookies, old.url()));
            self.contexts.lock().unwrap().remove(&old.browser_ctx);
            old.close().await;
            drop(old);
            self.sessions.lock().await.remove(name);
        }
        let headed = headed || self.headed;
        let mut last_err = None;
        for _ in 0..2 {
            let cdp = self.ensure_browser(headed).await?;
            match Session::create(cdp, name).await {
                Ok(mut s) => {
                    s.headed = headed;
                    if !no_auth {
                        s.load_auth_dir().await;
                    }
                    self.contexts.lock().unwrap().insert(
                        s.browser_ctx.clone(),
                        (s.tab_events.clone(), s.guard.clone()),
                    );
                    let mut note = None;
                    if let Some((cookies, url)) = carry.take() {
                        let cookies: Vec<_> =
                            cookies.iter().map(crate::login::clean_cookie).collect();
                        if !cookies.is_empty() {
                            let _ = s
                                .storage(
                                    "Storage.setCookies",
                                    serde_json::json!({ "cookies": cookies }),
                                )
                                .await;
                        }
                        let ctx = Ctx {
                            cwd: std::env::temp_dir(),
                            quiet: true,
                            full_after: false,
                            timeout: None,
                            strict_targets: false,
                            verbose: false,
                        };
                        if url.contains("://") && !url.starts_with("about:") {
                            let _ = s.exec(&["open".to_string(), url.clone()], &ctx).await;
                        }
                        note = Some(format!(
                            "! session {name} moved to a visible window (its cookies and page {url} came along; what was typed into the page did not). Other sessions keep running hidden"
                        ));
                    }
                    let s = Arc::new(Mutex::new(s));
                    self.sessions
                        .lock()
                        .await
                        .insert(name.to_string(), s.clone());
                    return Ok((s, note));
                }
                Err(e) => {
                    // browser probably died: force relaunch
                    if let Some(mut b) = self.browsers[headed as usize].lock().await.take() {
                        let _ = b.child.kill();
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap())
    }

    async fn handle(self: Arc<Self>, stream: Box<dyn crate::platform::Conn>) -> Result<()> {
        let (r, mut w) = tokio::io::split(stream);
        let mut line = String::new();
        BufReader::new(r).read_line(&mut line).await?;
        let req: Req = serde_json::from_str(&line)?;
        *self.last_used.lock().unwrap() = Instant::now();
        let stale = !req.build.is_empty()
            && req.build != self.build
            && self.warned.lock().unwrap().insert(req.session.clone());
        let mut resp = self.process(req).await;
        if stale && resp.code != 99 {
            resp.note.push_str("! wowsir was updated after this daemon started, so commands still run the old version. `wowsir stop` switches to the new one (it ends running sessions, including other agents').");
        }
        if resp.code == 99 {
            crate::platform::remove_endpoint(&endpoint());
        }
        let mut bytes = serde_json::to_vec(&resp)?;
        bytes.push(b'\n');
        w.write_all(&bytes).await?;
        w.flush().await?;
        if resp.code == 99 {
            self.shutdown().await;
        }
        Ok(())
    }

    async fn process(&self, req: Req) -> Resp {
        let cmd = req.cmd.first().map(|s| s.as_str()).unwrap_or("");
        match cmd {
            "stop" | "quit" => {
                return Resp {
                    out: "wowsir daemon stopped".into(),
                    code: 99,
                    ..Default::default()
                }
            }
            "sessions" => {
                let s = self.sessions.lock().await;
                let mut out = vec![];
                for (name, sess) in s.iter() {
                    let sess = sess.lock().await;
                    let win = if sess.headed { "  (window)" } else { "" };
                    out.push(format!("{name}  {}{win}", sess.url()));
                }
                return Resp {
                    out: if out.is_empty() {
                        "(no sessions)".into()
                    } else {
                        out.join("\n")
                    },
                    code: 0,
                    ..Default::default()
                };
            }
            "close" => {
                if let Some(s) = self.sessions.lock().await.remove(&req.session) {
                    let s = s.lock().await;
                    self.contexts.lock().unwrap().remove(&s.browser_ctx);
                    s.close().await;
                    return Resp {
                        out: format!("closed session {}", req.session),
                        code: 0,
                        ..Default::default()
                    };
                }
                return Resp {
                    out: format!("no session {}", req.session),
                    code: 0,
                    ..Default::default()
                };
            }
            "auth-reload" => {
                let sessions: Vec<_> = self.sessions.lock().await.values().cloned().collect();
                let mut n = 0;
                for s in sessions {
                    s.lock().await.load_auth_dir().await;
                    n += 1;
                }
                return Resp {
                    out: format!("saved logins reloaded into {n} session(s)"),
                    code: 0,
                    ..Default::default()
                };
            }
            "auth-forget" => {
                // args: domains... -- origins...
                let rest = &req.cmd[1..];
                let split = rest.iter().position(|a| a == "--").unwrap_or(rest.len());
                let domains: Vec<String> = rest[..split].to_vec();
                let origins: Vec<String> = rest
                    .get(split + 1..)
                    .map(|o| o.to_vec())
                    .unwrap_or_default();
                let sessions: Vec<_> = self.sessions.lock().await.values().cloned().collect();
                let mut removed = 0;
                for s in &sessions {
                    removed += s.lock().await.forget_site(&domains, &origins).await;
                }
                return Resp {
                    out: format!(
                        "removed {removed} cookies from {} running session(s)",
                        sessions.len()
                    ),
                    code: 0,
                    ..Default::default()
                };
            }
            "status" => {
                let hidden = self.browsers[0].lock().await.is_some();
                let visible = self.browsers[1].lock().await.is_some();
                let (mut n, mut w) = (0, 0);
                for s in self.sessions.lock().await.values() {
                    n += 1;
                    w += s.lock().await.headed as usize;
                }
                return Resp {
                    out: format!(
                        "daemon pid {} · browser {} · {} session(s){} · {}",
                        std::process::id(),
                        if hidden || visible { "up" } else { "down" },
                        n,
                        if w > 0 {
                            format!(" ({w} in a window)")
                        } else {
                            String::new()
                        },
                        match (hidden, visible) {
                            (true, true) => "headless + headed",
                            (false, true) => "headed",
                            _ => "headless",
                        }
                    ),
                    code: 0,
                    ..Default::default()
                };
            }
            _ => {}
        }
        let (sess, moved) = match self.session(&req.session, req.no_auth, req.headed).await {
            Ok(s) => s,
            Err(e) => {
                return Resp {
                    out: format!("FAIL could not start browser session: {e:#}"),
                    code: 1,
                    ..Default::default()
                }
            }
        };
        let mut s = sess.lock().await;
        let ctx = Ctx {
            cwd: PathBuf::from(&req.cwd),
            quiet: req.quiet,
            full_after: req.full_after,
            timeout: req.timeout.map(Duration::from_millis),
            strict_targets: req.strict_targets,
            verbose: req.verbose,
        };
        let mut resp = if let Some(batch) = req.batch {
            run_batch(&mut s, batch, ctx, req.show).await
        } else {
            let out = s.exec(&req.cmd, &ctx).await;
            Resp {
                out: out.text,
                code: if out.ok { 0 } else { 1 },
                ..Default::default()
            }
        };
        if let Some(m) = moved {
            resp.out = format!("{m}\n{}", resp.out);
        }
        resp
    }
}

/// Commands that only show the page: their output is the point, so `run` always prints it.
const SHOWS_PAGE: &[&str] = &[
    "snap", "snapshot", "s", "text", "html", "console", "logs", "net", "network", "url", "title",
    "cookies", "tabs", "errors", "locator", "selector", "eval", "js", "fetch", "download",
];

async fn run_batch(
    s: &mut Session,
    steps: Vec<(usize, Vec<String>)>,
    ctx: Ctx,
    show: bool,
) -> Resp {
    let t0 = Instant::now();
    let total = steps.len();
    let mut lines = vec![];
    let verbose = !ctx.quiet;
    let step_ctx = Ctx {
        cwd: ctx.cwd.clone(),
        quiet: !show || ctx.quiet,
        full_after: false,
        timeout: ctx.timeout,
        strict_targets: ctx.strict_targets,
        verbose: ctx.verbose,
    };
    for (i, (lineno, step)) in steps.iter().enumerate() {
        let last = i == total - 1;
        let c = if last && verbose { &ctx } else { &step_ctx };
        let out = s.exec(step, c).await;
        if !out.ok {
            lines.push(format!("line {lineno}: {}", out.text));
            lines.push(format!(
                "✗ failed at step {}/{total} · {}ms",
                i + 1,
                t0.elapsed().as_millis()
            ));
            return Resp {
                out: lines.join("\n"),
                code: 1,
                ..Default::default()
            };
        }
        let shows_page = step
            .first()
            .is_some_and(|c| SHOWS_PAGE.contains(&c.as_str()));
        if (last && verbose) || show || shows_page {
            lines.push(out.text);
        } else {
            // headline + any warnings, never snapshots
            let mut it = out.text.lines();
            if let Some(h) = it.next() {
                lines.push(h.to_string());
            }
            for l in
                it.filter(|l| l.starts_with("! ") || l.starts_with("→ ") || l.starts_with("… "))
            {
                lines.push(format!("  {l}"));
            }
        }
    }
    lines.push(format!(
        "✓ {total}/{total} steps passed · {}ms",
        t0.elapsed().as_millis()
    ));
    Resp {
        out: lines.join("\n"),
        code: 0,
        ..Default::default()
    }
}
