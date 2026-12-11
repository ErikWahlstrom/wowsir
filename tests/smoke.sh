#!/usr/bin/env bash
# Builds wowsir, serves the fixtures, runs every .wowsir test. Exit code != 0 on failure.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release -q
K="$PWD/target/release/wowsir"
PORT=8765
# own home = own daemon (always this build) and no saved logins from the user's machine
export WOWSIR_HOME="$(mktemp -d "${TMPDIR:-/tmp}/wowsir-smoke.XXXXXX")"
export WOWSIR_AUTH_DIR="$WOWSIR_HOME/auth"
export WOWSIR_READONLY_FILE="$WOWSIR_HOME/readonly"   # not the user's read-only site list
# --headed opens a second, hidden browser instead of a window (runners have no screen). Set
# before the daemon starts: it is the daemon that launches browsers.
export WOWSIR_TEST_NO_WINDOW=1
PY=$(command -v python3 || command -v python)   # Windows runners only have `python`
"$PY" tests/serve.py $PORT tests/fixtures & SRV=$!
trap 'kill $SRV 2>/dev/null; "$K" stop >/dev/null 2>&1; rm -rf "$WOWSIR_HOME"' EXIT
# Python starts slowly on Windows runners: wait (both names the tests use), and fail loudly
ready=""
for _ in $(seq 300); do
  if curl -s -o /dev/null "http://localhost:$PORT/index.html" && curl -s -o /dev/null "http://127.0.0.1:$PORT/index.html"; then ready=1; break; fi
  sleep 0.1
done
[ -n "$ready" ] || { echo "fixture server did not start on port $PORT"; exit 1; }
cd tests
# each file in its own fresh session, all at once
"$K" -s smoke -q run *.wowsir --parallel 8

# read-only guarantees that need a failing step (a .wowsir file stops at the first failure)
fail() { echo "FAIL: $*"; exit 1; }
"$K" -s ro -q open localhost:$PORT/agent.html >/dev/null
"$K" -s ro readonly strict >/dev/null
if "$K" -s ro -q click button:Save >/dev/null; then fail "strict read-only let a write pass"; fi
echo "✓ strict read-only fails the step that writes"
echo "ro.localhost lock" > "$WOWSIR_READONLY_FILE"   # *.localhost is loopback in Chrome
out=$("$K" -s lock open ro.localhost:$PORT/agent.html) || fail "open ro.localhost"
echo "$out" | grep -q "listed in .*(locked)" || fail "site rule not applied: $out"
if "$K" -s lock readonly off >/dev/null; then fail "a locked site's read-only could be turned off"; fi
"$K" -s lock -q click button:Save >/dev/null
"$K" -s lock text '#status' | grep -q "save failed" || fail "write went through on a locked site"
echo "✓ listed site opens read-only and stays locked"

# outline checks (a .wowsir file can't assert on `snap` output)
"$K" -s outline -q open localhost:$PORT/modal.html >/dev/null
"$K" -s outline -q click button:Ask >/dev/null
snap=$("$K" -s outline snap -i)
echo "$snap" | grep -q 'dialog "Unknown Tool Requested" modal' || fail "CSS-shown <dialog> missing from the outline: $snap"
echo "$snap" | grep -q 'button "Submit"' || fail "controls of a CSS-shown <dialog> missing: $snap"
if echo "$snap" | grep -qE 'Native hidden|Faded hidden'; then fail "a hidden <dialog> is in the outline: $snap"; fi
echo "✓ a <dialog> shown by CSS is in the outline, hidden ones are not"

# long runs of similar elements fold to a few plus a count; --in lists them all
"$K" -s markers -q open localhost:$PORT/markers.html >/dev/null
out=$("$K" -s markers snap)
echo "$out" | grep -q '… 55 more button' || fail "snap did not fold the markers: $out"
echo "$out" | grep -q 'button "Refresh"' || fail "content after the markers is missing: $out"
[ "$("$K" -s markers snap --in .map | grep -c 'button "Station')" = 60 ] || fail "snap --in did not list every marker"
out=$("$K" -s markers click button:Refresh)
echo "$out" | grep -q '… 55 more button' || fail "redrawn markers did not fold: $out"
[ "$(echo "$out" | wc -l)" -lt 20 ] || fail "output after redrawing the markers too long: $out"
echo "✓ similar siblings fold in snapshots and diffs"

# snap --viewport: sticky table headers show, rows behind sticky controls don't
"$K" -s sticky -q open localhost:$PORT/sticky.html >/dev/null
"$K" -s sticky -q viewport 800 400 >/dev/null
"$K" -s sticky -q scroll 'text=Station 40' >/dev/null
out=$("$K" -s sticky snap --viewport)
echo "$out" | grep -q 'row "Station | Wind"' || fail "sticky header row missing from snap --viewport: $out"
if echo "$out" | grep -q 'row "Station 33 '; then fail "a row behind the sticky header is in snap --viewport: $out"; fi
echo "$out" | grep -q 'row "Station 40 ' || fail "a visible row is missing from snap --viewport: $out"
echo "✓ snap --viewport keeps sticky headers and drops what they cover"
# snap --viewport inside a nested scroll panel: rows clipped by the panel or under its sticky bar are out
"$K" -s panel -q viewport 390 844 >/dev/null
"$K" -s panel -q open localhost:$PORT/panel.html >/dev/null
for scope in "" "--in #readings"; do
  out=$("$K" -s panel snap --viewport $scope)
  echo "$out" | grep -q 'row "Station | Reading"' || fail "panel header row missing ($scope): $out"
  echo "$out" | grep -q 'row "Station 13 ' || fail "visible panel row missing ($scope): $out"
  if echo "$out" | grep -qE 'row "Station (06|18|21) '; then fail "clipped/covered panel row in snap --viewport ($scope): $out"; fi
done
"$K" -s panel -q close >/dev/null
echo "✓ snap --viewport clips to scroll panels"

# export reads an unquoted selector with spaces as one target
printf 'open localhost:%s/twins.html\nclick #list [data-x=y]\n' $PORT > "$WOWSIR_HOME/sp.wowsir"
"$K" export "$WOWSIR_HOME/sp.wowsir" -o - | grep -qF "page.locator('#list [data-x=y]').click()" || fail "export split an unquoted selector"
echo "✓ export keeps an unquoted selector with spaces whole"

# a page the browser kept: say so on open, and fetch it fresh on demand
"$K" -s cache -q open localhost:$PORT/cached.html >/dev/null
out=$("$K" -s cache open localhost:$PORT/cached.html)
echo "$out" | grep -q "page came from the browser cache.*max-age=600" || fail "no cache warning on a cached page: $out"
"$K" -s cache cache | grep -q "document 200 from the browser cache" || fail "cache did not report the cached document"
out=$("$K" -s cache reload --hard)
if echo "$out" | grep -q "came from the browser cache"; then fail "reload --hard used the cache: $out"; fi
"$K" -s cache cache | grep -q "document 200 from the server" || fail "reload --hard did not ask the server"
echo "✓ a page served from the browser cache is reported; reload --hard fetches it fresh"

# ambiguous targets: a warning that names the twins, a failure inside a test file
"$K" -s twins -q open localhost:$PORT/twins.html >/dev/null
out=$("$K" -s twins click button:Delete) || fail "ambiguous click failed outside a test: $out"
echo "$out" | grep -q "2 elements match button:Delete: used @e[0-9]* (in \"Buy milk\"); also @e[0-9]* (in \"Walk dog\") → 'text=Walk dog >> button:Delete'" || fail "no ambiguity warning: $out"
"$K" -s twins record show | grep -q "click 'text=Buy milk >> button:Delete'" || fail "ambiguous click not recorded as the element it hit"
printf 'open localhost:%s/twins.html\nclick button:Delete\n' $PORT > "$WOWSIR_HOME/ambiguous.wowsir"
if "$K" -s amb run "$WOWSIR_HOME/ambiguous.wowsir" >/dev/null; then fail "a test with an ambiguous target passed"; fi
echo "✓ ambiguous targets warn, and fail inside a test file"

# Playwright: a ref's stable target and locator, and a test file converted
loc=$("$K" -s twins locator 'text=Walk dog >> button:Delete')
echo "$loc" | grep -q "^wowsir      'text=Walk dog >> button:Delete'" || fail "locator: $loc"
echo "$loc" | grep -q "^playwright  page.locator('\*', { has: page.getByText('Walk dog') })" || fail "locator: $loc"
spec=$("$K" export twins.wowsir -o -) || fail "export twins.wowsir"
echo "$spec" | grep -qF "await near(page.getByText('Walk dog'), page.getByRole('button', { name: 'Delete', exact: true })).click();" || fail "export: $spec"
"$K" -s twins record save "$WOWSIR_HOME/rec.spec.ts" | grep -q "Playwright test" || fail "record save .spec.ts"
grep -q "import { test, expect" "$WOWSIR_HOME/rec.spec.ts" || fail "record save .spec.ts wrote no Playwright test"
echo "✓ locator, export and record save .spec.ts produce Playwright code"

# no daemon: forced, and as a fallback when the daemon can't run (sockets blocked in a sandbox)
out=$(printf 'open localhost:%s/panel.html\nexpect text "Station 13"\n' $PORT | WOWSIR_NO_DAEMON=1 "$K" run -) || fail "no-daemon run: $out"
WOWSIR_NO_DAEMON=1 "$K" status | grep -q "no daemon running" || fail "no-daemon status"
# an unwritable daemon directory stands in for the sandbox (chmod has no effect on Windows; root ignores it)
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) ;; *) if [ "$(id -u)" != 0 ]; then
  mkdir -p "$WOWSIR_HOME/ro" && chmod 500 "$WOWSIR_HOME/ro"
  out=$(WOWSIR_HOME="$WOWSIR_HOME/ro/x" "$K" open localhost:$PORT/panel.html 2>&1) || fail "fallback without a daemon: $out"
  echo "$out" | grep -q "^! no daemon (it can't run here" || fail "no fallback note: $out"
  # the note goes to stderr: stdout is only the result, so a script can parse it
  out=$(WOWSIR_HOME="$WOWSIR_HOME/ro/x" "$K" eval '({n: 1 + 1})' 2>/dev/null) || fail "fallback eval: $out"
  [ "$out" = '{"n":2}' ] || fail "eval printed more than its result without a daemon: $out"
  chmod 700 "$WOWSIR_HOME/ro"
fi;; esac
echo "✓ commands run without a daemon when it can't start"

# Chrome's own sandbox can't start: retried with --no-sandbox; other start failures show Chrome's output
real="${WOWSIR_CHROME:-}"
for c in "$HOME"/Library/Caches/ms-playwright/chromium_headless_shell-*/chrome-*/*headless*shell \
  "$HOME"/.cache/ms-playwright/chromium_headless_shell-*/chrome-*/*headless*shell \
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" /usr/bin/google-chrome; do
  [ -n "$real" ] || { [ -x "$c" ] && real="$c"; }
done
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) real="";; esac   # Chrome can't exec a shell script there
if [ -n "$real" ]; then
  cat > "$WOWSIR_HOME/fakechrome" <<SH
#!/bin/sh
case "\$*" in *--no-sandbox*) exec "$real" "\$@";; esac
echo "FATAL:zygote_host_impl_linux.cc No usable sandbox! You can try using --no-sandbox." >&2
exit 1
SH
  printf '#!/bin/sh\necho "error while loading shared libraries: libnss3.so" >&2\nexit 127\n' > "$WOWSIR_HOME/badchrome"
  chmod +x "$WOWSIR_HOME/fakechrome" "$WOWSIR_HOME/badchrome"
  out=$(WOWSIR_NO_DAEMON=1 WOWSIR_NO_SANDBOX= WOWSIR_CHROME="$WOWSIR_HOME/fakechrome" "$K" open localhost:$PORT/panel.html 2>&1) || fail "no-sandbox retry: $out"
  echo "$out" | grep -q "running it with --no-sandbox" || fail "no-sandbox retry not reported: $out"
  out=$(WOWSIR_NO_DAEMON=1 WOWSIR_CHROME="$WOWSIR_HOME/badchrome" "$K" open about:blank 2>&1) && fail "a broken Chrome started"
  echo "$out" | grep -q "libnss3.so" || fail "Chrome's output missing from the start error: $out"
  echo "✓ Chrome start failures: sandbox retried, others explained"
fi

# run shows the page: snap/text output always; `run -` also prints what each action changed, and refs work within the run
out=$(printf 'open localhost:%s/twins.html\nsnap -i\nclick @e2\ntext h1\n' $PORT | WOWSIR_NO_DAEMON=1 "$K" run -) || fail "run - exploring: $out"
echo "$out" | grep -q 'button "Delete all" @e3' || fail "run - hid snap -i: $out"
echo "$out" | grep -q '+ "deleted Walk dog"' || fail "run - hid what changed: $out"
printf 'open localhost:%s/twins.html\nsnap -i\nclick @e2\nexpect text "deleted"\n' $PORT > "$WOWSIR_HOME/show.wowsir"
out=$("$K" -s show run "$WOWSIR_HOME/show.wowsir") || fail "run FILE: $out"
echo "$out" | grep -q 'button "Delete all" @e3' || fail "run FILE hid snap -i: $out"
if echo "$out" | grep -q 'deleted Walk dog'; then fail "run FILE printed what changed without --show: $out"; fi
"$K" -s show2 run "$WOWSIR_HOME/show.wowsir" --show | grep -q '+ "deleted Walk dog"' || fail "run FILE --show hid what changed"
echo "✓ run prints what the page shows; run - and --show print what changed"

# saved login with a parent-domain cookie (Domain=app.localhost) on plain http and a non-default
# port: a new session must send it to sub.app.localhost (regression: it was saved but not sent)
"$K" -s psave -q open "http://sub.app.localhost:$PORT/set-parent-cookie" >/dev/null
mkdir -p "$WOWSIR_AUTH_DIR"
"$K" -s psave -q state save "$WOWSIR_AUTH_DIR/sub.app.localhost.json" >/dev/null
"$K" -s psave -q close >/dev/null
grep -q '"domain": ".app.localhost"' "$WOWSIR_AUTH_DIR/sub.app.localhost.json" || fail "parent-domain cookie not saved: $(cat "$WOWSIR_AUTH_DIR/sub.app.localhost.json")"
out=$("$K" -s pload open "http://sub.app.localhost:$PORT/whoami")
echo "$out" | grep -q 'cookie: sid=abc123' || fail "saved parent-domain cookie not sent by a new session: $out"
out=$("$K" -s pload open "http://other.app.localhost:$PORT/whoami")
echo "$out" | grep -q 'cookie: sid=abc123' || fail "parent-domain cookie not sent to a sibling subdomain: $out"
"$K" -s pload -q close >/dev/null
rm -f "$WOWSIR_AUTH_DIR/sub.app.localhost.json"
echo "✓ saved parent-domain cookies are restored and sent (http, non-default port)"

# wowsir login must not say it worked halfway through a sign-in. Here the code step is on the
# site's own host at a URL that doesn't look like a sign-in page (regression: the window
# closed there, saved the half-done cookies and exited 0). WOWSIR_LOGIN_HEADLESS: no window in CI.
out=$(WOWSIR_LOGIN_HEADLESS=1 "$K" --timeout 30000 login "http://localhost:$PORT/mfa/app" 2>&1) || fail "login through a code step: $out"
out=$("$K" -s mfa open "http://localhost:$PORT/mfa/app")
echo "$out" | grep -q 'secret docs' || fail "login saved before the code step finished: $out"
"$K" -s mfa -q close >/dev/null
"$K" logout localhost >/dev/null || fail "logout localhost"
[ ! -e "$WOWSIR_AUTH_DIR/localhost.json" ] || fail "logout left the saved login"
if out=$(WOWSIR_LOGIN_HEADLESS=1 "$K" --timeout 8000 login "http://127.0.0.1:$PORT/mfa-stuck/app" 2>&1); then
  fail "login reported success for a sign-in left at the code step: $out"
fi
echo "$out" | grep -q "login incomplete" || fail "an unfinished login should say 'login incomplete': $out"
[ ! -e "$WOWSIR_AUTH_DIR/127.0.0.1.json" ] || fail "an incomplete login was saved"
echo "✓ login waits for the whole sign-in, checks it, and saves nothing when it is incomplete"

# saving pages: -o FILE on eval/text/html, and fetch (the server's response with the session's cookies)
"$K" -s dl -q open "http://sub.app.localhost:$PORT/set-parent-cookie" >/dev/null
"$K" -s dl eval -o "$WOWSIR_HOME/dl/e.json" 'JSON.stringify({t: document.title})' | grep -q "^wrote 9 bytes" || fail "eval -o"
[ "$(cat "$WOWSIR_HOME/dl/e.json")" = '{"t":"t"}' ] || fail "eval -o wrote: $(cat "$WOWSIR_HOME/dl/e.json")"
echo 'document.querySelector("p").textContent' > "$WOWSIR_HOME/get.js"
"$K" -s dl -q eval -o "$WOWSIR_HOME/dl/f.txt" --file "$WOWSIR_HOME/get.js" >/dev/null || fail "eval -o --file"
[ "$(cat "$WOWSIR_HOME/dl/f.txt")" = 'signed in' ] || fail "eval -o --file wrote: $(cat "$WOWSIR_HOME/dl/f.txt")"
"$K" -s dl text -o "$WOWSIR_HOME/dl/t.txt" >/dev/null && grep -q "signed in" "$WOWSIR_HOME/dl/t.txt" || fail "text -o"
"$K" -s dl html -o "$WOWSIR_HOME/dl/h.html" >/dev/null && grep -q "<p>signed in</p>" "$WOWSIR_HOME/dl/h.html" || fail "html -o"
out=$("$K" -s dl fetch "http://other.app.localhost:$PORT/whoami") || fail "fetch: $out"
echo "$out" | grep -q 'cookie: sid=abc123' || fail "fetch did not send the session's cookies to another origin: $out"
# relative to the page (no leading /: Git Bash on Windows rewrites /x into a file path)
"$K" -s dl fetch whoami -o "$WOWSIR_HOME/dl/w.html" | grep -q "^wrote" || fail "fetch -o"
grep -q 'cookie: sid=abc123' "$WOWSIR_HOME/dl/w.html" || fail "fetch -o (relative URL) wrote: $(cat "$WOWSIR_HOME/dl/w.html")"
if out=$("$K" -s dl fetch no-such-page 2>&1); then fail "fetch of a 404 succeeded: $out"; fi
echo "$out" | grep -q "HTTP 404" || fail "fetch 404 message: $out"
"$K" -s dl -q close >/dev/null
echo "✓ eval/text/html -o FILE and fetch save pages with the session's cookies"

# read-only on a busy sign-in page: one summary line for the blocked writes and the errors
# they caused; --verbose lists each
echo "ro.localhost" > "$WOWSIR_READONLY_FILE"
out=$("$K" -s noisy open "ro.localhost:$PORT/ro-noisy.html") || fail "open ro-noisy: $out"
echo "$out" | grep -q '^! read-only: blocked 5 writes: POST /collect ×3, POST /api/session/refresh, POST /api/telemetry (+2 page errors they caused)' || fail "no read-only summary: $out"
if echo "$out" | grep -q -e 'blocked POST /collect?e=view' -e 'uncaught TypeError'; then fail "read-only detail shown without --verbose: $out"; fi
echo "$out" | grep -q 'console.warn: cookie banner' || fail "summary hid an unrelated warning: $out"
out=$("$K" -s noisy --verbose reload)
echo "$out" | grep -q 'blocked POST /collect?e=view' && echo "$out" | grep -q 'uncaught TypeError: Failed to fetch' || fail "--verbose did not list each: $out"
"$K" -s noisy -q close >/dev/null
echo "✓ read-only folds blocked writes into one line; --verbose lists them"

# a window per session: --headed moves only that session (with its cookies and page) to a
# visible browser; the others keep running (WOWSIR_TEST_NO_WINDOW, set above: hidden here too)
"$K" -s hid -q open "localhost:$PORT/panel.html" >/dev/null
"$K" -s win -q open "http://sub.app.localhost:$PORT/set-parent-cookie" >/dev/null
out=$("$K" -s win --headed open "http://sub.app.localhost:$PORT/whoami") || fail "--headed on a hidden session: $out"
echo "$out" | grep -q '^! session win moved to a visible window' || fail "no move note: $out"
echo "$out" | grep -q 'cookie: sid=abc123' || fail "cookies did not move with the session: $out"
"$K" -s win url | grep -q "/whoami" || fail "moved session lost its page"
"$K" -s hid url | grep -q "panel.html" || fail "--headed on one session ended another"
"$K" sessions | grep -q "^win .*(window)" || fail "sessions does not mark the window: $("$K" sessions)"
"$K" status | grep -q "1 in a window" || fail "status: $("$K" status)"
out=$("$K" -s win --headed url)
if echo "$out" | grep -q "moved"; then fail "a session already in a window moved again: $out"; fi
"$K" -s win -q close >/dev/null; "$K" -s hid -q close >/dev/null
echo "✓ --headed moves one session to a window and leaves the others running"

# saved logins: encrypted for the Windows user (DPAPI) and still loaded; `login --keep`
# deletes one when its time is up; the success message says how to remove it
out=$(WOWSIR_LOGIN_HEADLESS=1 "$K" --timeout 30000 login "http://localhost:$PORT/mfa/app" --keep 6s 2>&1) || fail "login --keep: $out"
echo "$out" | grep -q '`wowsir logout localhost` deletes it; it deletes itself after 6s' || fail "login does not say how to remove it: $out"
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*)
  grep -q '"wowsirProtected"' "$WOWSIR_AUTH_DIR/localhost.json" || fail "saved login not encrypted on Windows"
  if grep -q 'mfa_auth' "$WOWSIR_AUTH_DIR/localhost.json"; then fail "cookie readable in the saved login on Windows"; fi
  echo "$out" | grep -q "encrypted for this Windows user" || fail "login does not say it is encrypted: $out"
  ;;
esac
"$K" -s keep1 open "http://localhost:$PORT/mfa/app" | grep -q 'secret docs' || fail "saved login (encrypted on Windows) did not load"
"$K" -s keep1 -q close >/dev/null
sleep 6
out=$("$K" -s keep2 open "http://localhost:$PORT/mfa/app")
echo "$out" | grep -q "reached its \`login --keep\` time and was deleted" || fail "no note for a login past --keep: $out"
[ ! -e "$WOWSIR_AUTH_DIR/localhost.json" ] || fail "a login past --keep was not deleted"
"$K" -s keep2 -q close >/dev/null
echo "✓ saved logins: encrypted on Windows, --keep deletes them, login says how to remove one"
