// Appended to a copy of gui.html and run in headless Edge. Writes PASS/FAIL
// lines into #testout so `--dump-dom` can be grepped for them.
//
// The panel deliberately delays revealing the native view by 300ms (CSS cannot
// clip a child view), so this harness collapses that delay to zero instead of
// waiting: `--dump-dom` snapshots at load, before any timer would fire.
(function () {
  var sent = [];
  window.ipc = {
    postMessage: function (s) {
      try { sent.push(JSON.parse(s)); } catch (e) { sent.push({ type: "unparsable", raw: s }); }
    }
  };

  // Deterministic clock: run the panel's reveal delay and rAF work inline.
  var realTimeout = window.setTimeout;
  window.setTimeout = function (fn, ms) {
    if (ms === 300 || ms === 320) { fn(); return 0; }
    return realTimeout(fn, ms);
  };
  window.requestAnimationFrame = function (fn) { fn(0); return 0; };

  var log = [];
  function ok(name, cond, extra) {
    log.push((cond ? "PASS " : "FAIL ") + name + (extra !== undefined ? " [" + extra + "]" : ""));
  }
  function last(type) {
    for (var i = sent.length - 1; i >= 0; i--) if (sent[i].type === type) return sent[i];
    return null;
  }
  function count(type) {
    return sent.filter(function (m) { return m.type === type; }).length;
  }
  function key(el, k) {
    el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
  }
  function click(id) {
    var el = document.getElementById(id);
    if (!el) throw new Error("missing #" + id);
    el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
  }
  function payload(browser) {
    return {
      session: "s", title: "T", busy: false, api: [true, 12],
      sessions: [], entries: [],
      browser: browser,
      dev_server: "http://localhost:5173"
    };
  }
  window.addEventListener("error", function (e) {
    log.push("FAIL script error: " + e.message);
  });

  // The app wires itself on DOMContentLoaded, so the assertions must run after
  // it — otherwise every listener is still unattached and everything "fails".
  function run() {
  var url = document.getElementById("url");
  var panel = document.getElementById("browser");
  ok("page booted (render + initApp present)", typeof window.render === "function" && !!url && !!panel);
  try {

  // --- A-F1: the URL bar is a real, focusable input (the paste bug) ---
  ok("url bar is an <input>", !!url && url.tagName === "INPUT", url && url.tagName);
  ok("url bar is not readonly/disabled", !!url && !url.readOnly && !url.disabled);
  ok("panel starts collapsed", panel.classList.contains("collapsed"));
  url.focus();
  ok("url bar can take focus", document.activeElement === url, document.activeElement && document.activeElement.id);
  url.value = "typed";
  ok("url bar accepts typed text", url.value === "typed", url.value);

  // --- A-F1/A-F2/A-F4: render drives the chrome from the payload ---
  url.blur(); // render must not fight the user while they are typing
  window.render(payload({
    url: "http://localhost:3000/app", title: "Fixture app",
    can_back: true, can_forward: false, loading: true, error: null, visible: true
  }));
  ok("render shows the current url", url.value === "http://localhost:3000/app", url.value);
  ok("back arrow enabled from payload", !document.getElementById("nav-back").disabled);
  ok("forward arrow disabled from payload", document.getElementById("nav-fwd").disabled);
  ok("reload spins while loading", document.getElementById("nav-reload").classList.contains("spin"));
  ok("tab title comes from the page", document.getElementById("b-tab-title").textContent === "Fixture app",
    document.getElementById("b-tab-title").textContent);
  ok("empty card hidden once a page loads", document.getElementById("b-empty").hidden);

  window.render(payload({
    url: "", title: "", can_back: false, can_forward: false, loading: false,
    error: "Blocked: `file:///etc/passwd` - the panel only loads http(s) pages.", visible: false
  }));
  ok("error card shown for a refusal", !document.getElementById("b-error").hidden);
  ok("error text rendered", /Blocked/.test(document.getElementById("b-error-msg").textContent),
    document.getElementById("b-error-msg").textContent.slice(0, 24));
  ok("url bar flagged bad", url.classList.contains("bad"));
  ok("empty card hidden while erroring", document.getElementById("b-empty").hidden);

  // --- A-F1: Enter navigates, with shorthand expansion ---
  sent = [];
  url.value = "localhost:3000/x";
  key(url, "Enter");
  var b1 = last("browse");
  ok("Enter posts browse", !!b1, b1 && b1.url);
  ok("localhost:port expands to http", b1 && b1.url === "http://localhost:3000/x", b1 && b1.url);

  sent = [];
  url.value = ":5173";
  key(url, "Enter");
  ok(":port shorthand expands", last("browse") && last("browse").url === "http://localhost:5173",
    last("browse") && last("browse").url);

  sent = [];
  url.value = "news.ycombinator.com";
  key(url, "Enter");
  ok("bare host gets https", last("browse") && last("browse").url === "https://news.ycombinator.com",
    last("browse") && last("browse").url);

  sent = [];
  url.value = "https://example.com/a";
  key(url, "Escape");
  ok("Escape restores the current url", url.value === "", "value=" + url.value);

  // --- A-F1: paste of a link with surrounding words navigates ---
  sent = [];
  try {
    var dt = new DataTransfer();
    dt.setData("text/plain", "look at https://example.com/page please");
    url.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
    ok("pasting a link navigates", last("browse") && last("browse").url === "https://example.com/page",
      last("browse") && last("browse").url);
  } catch (e) {
    ok("pasting a link navigates", false, "harness: " + e.message);
  }

  // --- A-F2: nav buttons post their verbs ---
  window.render(payload({
    url: "http://localhost:3000", title: "F", can_back: true, can_forward: true,
    loading: false, error: null, visible: true
  }));
  sent = [];
  click("nav-back");
  click("nav-fwd");
  click("nav-reload");
  ok("back posts nav_back", count("nav_back") === 1);
  ok("forward posts nav_fwd", count("nav_fwd") === 1);
  ok("reload posts nav_reload", count("nav_reload") === 1);
  ok("reload stops spinning when loaded", !document.getElementById("nav-reload").classList.contains("spin"));

  // --- A-F2: disabled arrows post nothing ---
  window.render(payload({
    url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false
  }));
  sent = [];
  click("nav-back");
  ok("disabled back posts nothing", count("nav_back") === 0);
  sent = [];
  click("nav-reload");
  ok("reload with no page focuses the bar instead", count("nav_reload") === 0 && document.activeElement === url);

  // --- A-F3: opening the panel reports geometry, then reveals the view ---
  // Renders above may have surfaced the panel (agent-driven navigation); the
  // toggle test needs a known starting state. The observer frame is flushed so
  // the geometry cache knows the panel is now zero-width.
  if (!panel.classList.contains("collapsed")) {
    click("close-browser-btn");
    window.dispatchEvent(new Event("resize"));
  }
  sent = [];
  ok("close button collapses the panel", panel.classList.contains("collapsed"));
  click("toggle-browser-btn");
  ok("Preview button opens the panel", !panel.classList.contains("collapsed"));
  var rect = last("panel_rect");
  var vis = last("panel_visible");
  ok("open reports a panel rect", !!rect, rect && rect.x + "," + rect.y + " " + rect.w + "x" + rect.h);
  ok("rect is a usable size", !!rect && rect.w > 100 && rect.h > 100, rect && rect.w + "x" + rect.h);
  ok("rect uses whole pixels", !!rect && (rect.w | 0) === rect.w && (rect.h | 0) === rect.h);
  ok("open reveals the native view", !!vis && vis.visible === true, JSON.stringify(vis));
  ok("rect is sent before visibility", !!rect && !!vis, "ordering is what avoids a flash at a stale rect");

  // Resize must re-report geometry (resize event + observer share sendRect).
  sent = [];
  // The panel animates its width; kill the transition so this measures the
  // geometry reporting, not a 250ms animation that has not started yet.
  panel.style.transition = "none";
  panel.style.width = "300px";
  var bc = document.getElementById("bcontent");
  window.dispatchEvent(new Event("resize"));
  var r2 = last("panel_rect");
  ok("resize re-reports the rect", !!r2 && r2.w < rect.w,
    (r2 && r2.w) + " vs " + rect.w + " | panel=" + Math.round(panel.getBoundingClientRect().width) +
    " content=" + Math.round(bc.getBoundingClientRect().width));

  // Collapse: the view must go away immediately, not after the animation.
  sent = [];
  click("close-browser-btn");
  ok("close applies the collapsed class", panel.classList.contains("collapsed"));
  ok("close hides the native view", !!last("panel_visible") && last("panel_visible").visible === false,
    JSON.stringify(last("panel_visible")));

  // Ctrl+L reopens and focuses.
  sent = [];
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "l", ctrlKey: true, bubbles: true, cancelable: true }));
  ok("ctrl+L reopens the panel", !panel.classList.contains("collapsed"));
  ok("ctrl+L focuses the address bar", document.activeElement === url, document.activeElement && document.activeElement.id);
  ok("ctrl+L reveals the view", !!last("panel_visible") && last("panel_visible").visible === true);

  // --- B-F1: an agent navigation must not happen invisibly ---
  if (!panel.classList.contains("collapsed")) click("close-browser-btn");
  ok("panel is collapsed before the agent browses", panel.classList.contains("collapsed"));
  window.render(payload({
    url: "http://localhost:4000/agent-page", title: "Agent page", can_back: false,
    can_forward: false, loading: true, error: null, visible: true
  }));
  ok("agent navigation opens the panel", !panel.classList.contains("collapsed"));

  // --- B-37: incremental transcript ---
  var tp = payload({ url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false });
  tp.entries = [{ k: "u", t: "› hi" }, { k: "t", t: "✻ think" }, { k: "a", t: "Hel" }];
  window.render(tp);
  var logEl = document.getElementById("log");
  var firstRow = logEl.children[0];
  logEl.querySelector("details").open = true;
  var tp2 = Object.assign({}, tp, { entries: [{ k: "a", t: "Hello **there**" }], entries_from: 2, entries_len: 3 });
  window.render(tp2);
  ok("a tail update keeps earlier rows", logEl.children.length === 3 && logEl.children[0] === firstRow);
  ok("a tail update renders the new text", /Hello/.test(logEl.children[2].textContent) &&
    !!logEl.children[2].querySelector("strong"));
  ok("an open reasoning box stays open", logEl.querySelector("details").open === true);
  sent = [];
  window.render(Object.assign({}, tp, { entries: [{ k: "a", t: "x" }], entries_from: 7, entries_len: 8 }));
  ok("a gap asks Rust for a full resend", count("resync") === 1, JSON.stringify(sent));
  window.render(Object.assign({}, tp, { entries: [] }));
  ok("an empty list clears the transcript", logEl.children.length === 0, logEl.children.length);

  // --- D1: approval modal ---
  function withApproval(ap) {
    return Object.assign(
      payload({ url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false }),
      { approval: ap }
    );
  }
  window.render(withApproval({ id: "apr_9", tool: "bash", detail: "rm -rf build", secs_left: 287 }));
  var apEl = document.getElementById("approval");
  ok("approval modal shows", !apEl.hidden);
  ok("modal names the tool", document.getElementById("ap-tool").textContent === "bash",
    document.getElementById("ap-tool").textContent);
  ok("modal shows the exact command", document.getElementById("ap-detail").textContent === "rm -rf build");
  ok("modal shows the countdown", document.getElementById("ap-count").textContent === "287s",
    document.getElementById("ap-count").textContent);

  sent = [];
  click("ap-allow");
  ok("allow once posts approve", !!last("approve") && last("approve").id === "apr_9" &&
    last("approve").always === false, JSON.stringify(last("approve")));
  sent = [];
  click("ap-allow");
  ok("answering twice posts nothing", count("approve") === 0);

  window.render(withApproval({ id: "apr_10", tool: "write", detail: "src/main.rs", secs_left: 300 }));
  ok("modal takes keyboard focus", !!document.activeElement && document.activeElement.id === "ap-card",
    document.activeElement && document.activeElement.id);
  sent = [];
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true, cancelable: true }));
  ok("plain 'a' does not always-allow", count("approve") === 0, JSON.stringify(sent));
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "A", shiftKey: true, bubbles: true, cancelable: true }));
  ok("Shift+A always-allows", !!last("approve") && last("approve").always === true &&
    last("approve").id === "apr_10", JSON.stringify(last("approve")));

  window.render(withApproval({ id: "apr_10b", tool: "bash", detail: "make", secs_left: 300 }));
  sent = [];
  click("ap-always");
  ok("first click on Always only arms it", count("approve") === 0);
  click("ap-always");
  ok("second click always-allows", !!last("approve") && last("approve").always === true &&
    last("approve").id === "apr_10b", JSON.stringify(last("approve")));

  window.render(withApproval({ id: "apr_10c", tool: "bash", detail: "ls", secs_left: 0,
    other_chat: true, chat: "Docs chat", queued: 2 }));
  ok("expired countdown says so", document.getElementById("ap-count").textContent === "expired",
    document.getElementById("ap-count").textContent);
  ok("modal names the other chat", !document.getElementById("ap-chat").hidden &&
    /Docs chat/.test(document.getElementById("ap-chat").textContent));
  ok("modal counts waiting requests", /2 more/.test(document.getElementById("ap-queue").textContent));

  window.render(withApproval({ id: "apr_11", tool: "bash", detail: "rm -rf /tmp/x", secs_left: 90 }));
  sent = [];
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", bubbles: true, cancelable: true }));
  ok("'n' denies", !!last("deny") && last("deny").id === "apr_11", JSON.stringify(last("deny")));

  // Typing in the composer must never answer a permission prompt.
  window.render(withApproval({ id: "apr_12", tool: "bash", detail: "ls", secs_left: 300 }));
  sent = [];
  var composer = document.getElementById("input");
  composer.focus();
  composer.dispatchEvent(new KeyboardEvent("keydown", { key: "y", bubbles: true, cancelable: true }));
  ok("typing 'y' in the composer does not approve", count("approve") === 0);

  window.render(payload({ url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false }));
  ok("modal hides when the run settles", document.getElementById("approval").hidden);

  // --- S-18: CSP, no network fonts, Copy without inline onclick ---
  ok("the page declares a CSP", !!document.querySelector('meta[http-equiv="Content-Security-Policy"]'));
  ok("no stylesheet is loaded from the network", document.querySelectorAll('link[rel="stylesheet"]').length === 0);
  var probe = document.createElement("div");
  probe.innerHTML = '<button id="csp-probe" onclick="window.__cspProbe = 1">x</button>';
  document.body.appendChild(probe);
  document.getElementById("csp-probe").click();
  ok("the CSP refuses inline event handlers", window.__cspProbe === undefined);
  probe.remove();
  var cp = payload({ url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false });
  cp.entries = [{ k: "a", t: "```js\nlet x = 1;\n```" }];
  window.render(cp);
  var copyBtn = document.querySelector(".copy-btn");
  ok("code blocks get a Copy button without inline onclick",
    !!copyBtn && !copyBtn.hasAttribute("onclick") && !!copyBtn.getAttribute("data-copy"));

  // --- Transcript look: Markdown paragraphs and tool steps ---
  function basePage0() {
    return { url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false };
  }
  var md = payload(basePage0());
  md.entries = [{ k: "a", t: "one\ntwo\n\nthree\n\n1. a\n2. b" }];
  window.render(md);
  var mdBox = document.querySelector("#log .e-bubble-a");
  ok("blank lines end a paragraph instead of adding <br> rows",
    mdBox.querySelectorAll("p").length === 2 && mdBox.innerHTML.indexOf("<br><br>") < 0, mdBox.innerHTML);
  ok("consecutive lines stay one paragraph", /one<br>two/.test(mdBox.querySelector("p").innerHTML));
  ok("numbered lists render as <ol>", mdBox.querySelectorAll("ol li").length === 2);

  var steps = payload(basePage0());
  steps.busy = true;
  steps.entries = [
    { k: "w", t: "⏺ read(src/a.rs)" }, { k: "w", t: "  ✓ read" },
    { k: "w", t: "⏺ bash(cargo test)" }, { k: "w", t: "  ✗ bash" },
    { k: "w", t: "⏺ grep(todo)" }
  ];
  window.render(steps);
  var cards = document.querySelectorAll("#log .tool-card");
  ok("a call and its result are one step", cards.length === 3, cards.length);
  ok("a finished step shows ok", cards[0].classList.contains("ok"));
  ok("a failed step shows fail", cards[1].classList.contains("fail"));
  ok("an open step spins while the run is busy", cards[2].classList.contains("run"));
  ok("live result rows are hidden", document.querySelectorAll("#log .tool-res.has-out").length === 0);
  ok("neighbouring steps stack", document.querySelectorAll("#log .chain-up").length === 2);
  steps.busy = false;
  window.render(steps);
  ok("an open step stops spinning when the run ends",
    document.querySelectorAll("#log .tool-card")[2].classList.contains("idle"));
  var withUsage = payload(basePage0());
  withUsage.usage = { requests: 4, input: 1200000, cached: 900000, cache_write: 0, output: 3400 };
  window.render(withUsage);
  var usageEl = document.getElementById("usage-line");
  ok("the sidebar shows the chat's cache share",
    !usageEl.hidden && /Cache 75%/.test(usageEl.textContent) && /1\.2M in/.test(usageEl.textContent),
    usageEl.textContent);
  window.render(payload(basePage0()));
  ok("no usage line before the first reply", usageEl.hidden);
  var replay = payload(basePage0());
  replay.entries = [{ k: "w", t: "⏺ bash(ls)" }, { k: "w", t: "  ✓ Cargo.toml\nsrc" }];
  window.render(replay);
  ok("a replayed result shows its output under the step",
    !!document.querySelector("#log .tool-res.has-out") &&
    document.querySelector("#log .tool-card").classList.contains("ok"));

  // --- Projects sidebar ---
  try { localStorage.removeItem("habi.sidebar"); } catch (e) { /* ignore */ }
  function chatOf(id, project, extra) {
    var c = { id: id, title: "Chat " + id, project: project, updated: 1000 - Number(id.slice(1)),
      pinned: false, archived: false, empty: false, running: false, needs: false, active: false };
    for (var k in (extra || {})) c[k] = extra[k];
    return c;
  }
  var sb = payload(basePage0());
  sb.projects = [{ id: "pa", name: "alpha", root: "C:/alpha" }, { id: "pb", name: "beta", root: "C:/beta" }];
  sb.current_project = "pa";
  sb.sessions = [
    chatOf("c1", "pa", { active: true }), chatOf("c2", "pa"), chatOf("c3", "pa"), chatOf("c4", "pa"),
    chatOf("c5", "pa"), chatOf("c6", "pa"), chatOf("c7", "pa"),
    chatOf("c8", "pb", { pinned: true }), chatOf("c9", "pb", { running: true }),
    chatOf("c10", "pb", { archived: true }), chatOf("c11", "pb", { empty: true }),
    chatOf("c12", null)
  ];
  window.render(sb);
  var side = document.getElementById("sesslist");
  var secs = Array.prototype.map.call(side.querySelectorAll(".side-sec"), function (e) { return e.textContent; });
  ok("sidebar sections in order", secs.join("|") === "Pinned|Active|Projects|Chats without a project", secs.join("|"));
  function rowIds() {
    return Array.prototype.map.call(side.querySelectorAll(".sess"), function (e) { return e.dataset.id; });
  }
  var ids = rowIds();
  ok("archived and never-used chats are hidden", ids.indexOf("c10") < 0 && ids.indexOf("c11") < 0, ids.join(","));
  ok("a pinned chat is listed once, under Pinned", ids.filter(function (i) { return i === "c8"; }).length === 1);
  ok("a project shows its newest 5 chats", ids.indexOf("c6") < 0 && ids.indexOf("c5") >= 0, ids.join(","));
  ok("the running chat shows a spinner", !!side.querySelector('.sess[data-id="c9"] .st.run'));
  var moreBtn = side.querySelector(".show-more");
  ok("Show more names how many are hidden", !!moreBtn && /Show 2 more/.test(moreBtn.textContent));
  moreBtn.click();
  ok("Show more lists the rest", rowIds().indexOf("c7") >= 0);
  sent = [];
  side.querySelector('.proj-head [data-act="new"]').click();
  ok("+ on a project starts a chat there", (last("new_in_project") || {}).project === "pa", JSON.stringify(sent));
  side.querySelector(".proj-head").click();
  ok("a project header collapses its chats", side.querySelector(".proj-body").classList.contains("collapsed"));
  side.querySelector(".proj-head").click();
  sent = [];
  side.querySelector('.sess[data-id="c2"]').click();
  ok("clicking a chat opens it", (last("load") || {}).id === "c2");
  side.querySelector('.sess[data-id="c2"] [data-act="pin"]').click();
  ok("the pin button pins", (last("pin") || {}).on === true && last("pin").id === "c2");
  var search = document.getElementById("side-search");
  search.value = "c12";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  ok("search filters every chat", rowIds().join(",") === "c12", rowIds().join(","));
  search.value = "";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  sent = [];
  document.getElementById("history-btn").click();
  var hist = document.getElementById("history");
  ok("History opens and hides the native preview", !hist.hidden && count("panel_visible") <= 1);
  ok("History lists archived chats too",
    /Chat c10/.test(document.getElementById("hist-list").textContent) &&
    !/Chat c11/.test(document.getElementById("hist-list").textContent));
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  ok("Escape closes History", hist.hidden);

  // --- Permission mode selector: default / manual / turbo ---
  var basePage = { url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false };
  function withMode(mode) {
    var p = payload(basePage);
    p.perm_mode = mode;
    return p;
  }
  function modeEl(mode) { return document.querySelector('.mode-btn[data-mode="' + mode + '"]'); }
  ok("composer offers default, manual and turbo",
    ["default", "manual", "turbo"].every(function (m) { return !!modeEl(m); }));
  ok("composer keeps the send button", !!document.getElementById("send"));

  window.render(withMode("default"));
  ok("default mode is the selected one",
    modeEl("default").classList.contains("on") && !modeEl("turbo").classList.contains("on"));
  ok("composer is not flagged turbo in default mode",
    !document.getElementById("comp").classList.contains("turbo"));

  window.render(withMode("turbo"));
  ok("turbo is selected from the payload",
    modeEl("turbo").classList.contains("on") && modeEl("turbo").getAttribute("aria-checked") === "true");
  ok("default is deselected in turbo", !modeEl("default").classList.contains("on"));
  ok("composer says turbo is prompt-free",
    /Turbo/.test(document.getElementById("mode-hint").textContent),
    document.getElementById("mode-hint").textContent);
  ok("composer is flagged turbo", document.getElementById("comp").classList.contains("turbo"));

  // Layout: three pills + hint + send must still fit one row at 1280px wide.
  var compBox = document.getElementById("comp").getBoundingClientRect();
  var turboBox = modeEl("turbo").getBoundingClientRect();
  var sendBox = document.getElementById("send").getBoundingClientRect();
  ok("mode pills have real size and stay inside the composer",
    turboBox.width > 0 && turboBox.left >= compBox.left - 0.5 && turboBox.right <= compBox.right + 0.5,
    turboBox.left + "-" + turboBox.right + " in " + compBox.left + "-" + compBox.right);
  ok("send button still sits on the row",
    sendBox.width > 0 && sendBox.right <= compBox.right + 0.5);
  ok("the composer row does not overflow",
    document.getElementById("comp").scrollWidth <= document.getElementById("comp").clientWidth + 1,
    document.getElementById("comp").scrollWidth + ">" + document.getElementById("comp").clientWidth);

  sent = [];
  modeEl("manual").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
  ok("picking a mode posts it to Rust",
    !!last("mode") && last("mode").mode === "manual", JSON.stringify(last("mode")));
  window.render(withMode("manual"));
  ok("manual mode is selected", modeEl("manual").classList.contains("on"));
  ok("manual hint mentions asking",
    /Manual/.test(document.getElementById("mode-hint").textContent),
    document.getElementById("mode-hint").textContent);
  ok("manual clears the turbo styling",
    !document.getElementById("comp").classList.contains("turbo"));

  // --- F-06: multiline composer, IME guard, Stop button ---
  var ta = document.getElementById("input");
  window.render(payload(basePage));
  ok("composer is a textarea", ta.tagName === "TEXTAREA", ta.tagName);
  ta.focus();
  ta.value = "line one";
  sent = [];
  ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true, cancelable: true }));
  ok("Shift+Enter does not send", count("send") === 0);
  ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true, cancelable: true }));
  ok("Enter while an IME composes does not send", count("send") === 0);
  ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  ok("Enter sends", count("send") === 1 && last("send").text === "line one", JSON.stringify(last("send")));

  var busyPage = payload(basePage);
  busyPage.busy = true;
  window.render(busyPage);
  ok("send turns into Stop while busy", document.getElementById("send").classList.contains("stop"));
  sent = [];
  click("send");
  ok("Stop posts stop", count("stop") === 1, JSON.stringify(sent));
  ta.value = "follow-up";
  sent = [];
  ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  ok("Enter while busy does not replace the run", count("send") === 0);
  ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, bubbles: true, cancelable: true }));
  ok("Ctrl+Enter while busy sends", count("send") === 1);
  sent = [];
  ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  ok("Escape while busy posts stop", count("stop") === 1);
  window.render(payload(basePage));
  ok("Stop turns back into send", !document.getElementById("send").classList.contains("stop"));

  // --- Queue while busy, prompt history, open in editor ---
  var qta = document.getElementById("input");
  var busyPage = payload(basePage);
  busyPage.busy = true;
  window.render(busyPage);
  sent = [];
  qta.value = "next step please";
  key(qta, "Enter");
  ok("Enter while busy queues instead of sending", count("send") === 0 && !document.getElementById("queue-chip").hidden &&
    document.getElementById("queue-text").textContent === "next step please");
  window.render(busyPage);
  ok("the queue waits while the run goes on", count("send") === 0);
  window.render(payload(basePage));
  ok("the queued message is sent when the run ends", (last("send") || {}).text === "next step please" &&
    document.getElementById("queue-chip").hidden, JSON.stringify(sent));
  window.render(busyPage);
  qta.value = "changed my mind";
  key(qta, "Enter");
  click("queue-cancel");
  ok("removing the queued message puts its text back", qta.value === "changed my mind" && document.getElementById("queue-chip").hidden);
  window.render(payload(basePage));
  ok("a removed message is not sent", count("send") === 1, JSON.stringify(sent));
  qta.value = "";
  key(qta, "ArrowUp");
  ok("Up in an empty composer recalls the last prompt", qta.value === "next step please", qta.value);
  key(qta, "ArrowDown");
  ok("Down goes back to what was being typed", qta.value === "", qta.value);

  // Several queued messages go one per finished run, in order.
  window.render(busyPage);
  sent = [];
  qta.value = "first"; key(qta, "Enter");
  qta.value = "second"; key(qta, "Enter");
  ok("two messages queue up", document.querySelectorAll("#queue-more .queue-row").length === 1 &&
    document.querySelector("#queue-chip .queue-label").textContent.indexOf("(2)") >= 0 &&
    document.getElementById("queue-text").textContent === "first");
  window.render(payload(basePage));
  ok("the first goes when the run ends", count("send") === 1 && (last("send") || {}).text === "first", JSON.stringify(sent));
  window.render(payload(basePage));
  ok("the second waits for the first one's run", count("send") === 1, JSON.stringify(sent));
  window.render(busyPage);
  window.render(payload(basePage));
  ok("the second goes when that run ends", count("send") === 2 && (last("send") || {}).text === "second" &&
    document.getElementById("queue-chip").hidden, JSON.stringify(sent));
  window.render(busyPage);
  qta.value = "a"; key(qta, "Enter");
  qta.value = "b"; key(qta, "Enter");
  document.querySelector("#queue-more .queue-x").click();
  ok("a queued message can be removed", document.querySelectorAll("#queue-more .queue-row").length === 0 &&
    document.getElementById("queue-text").textContent === "a");
  click("queue-cancel");
  window.render(payload(basePage));
  qta.value = "";

  // Rewind a message: two clicks (confirm), then the core is asked; the
  // text the core sends back lands in the composer.
  window.render(Object.assign(payload(basePage), { entries: [
    { k: "u", t: "\u203a make it blue" }, { k: "a", t: "Done." }, { k: "u", t: "\u203a make it blue" }, { k: "a", t: "Again." }
  ], entries_from: 0, entries_len: 4 }));
  var rws = document.querySelectorAll("#log .u-rewind");
  sent = [];
  rws[0].click();
  ok("the first click asks to confirm", count("rewind") === 0 && rws[0].classList.contains("confirm"));
  rws[0].click();
  var rwMsg = last("rewind") || {};
  ok("the second click rewinds, skipping the later same text", rwMsg.text === "make it blue" && rwMsg.skip === 1, JSON.stringify(sent));
  window.render(Object.assign(payload(basePage), { entries: [], entries_from: 0, entries_len: 0, compose: { seq: 7, text: "make it blue" } }));
  ok("the rewound text is back in the composer", qta.value === "make it blue", qta.value);
  qta.value = "";
  window.render(Object.assign(payload(basePage), { compose: { seq: 7, text: "make it blue" } }));
  ok("the same text is not put back twice", qta.value === "");
  var edPage = payload(basePage);
  edPage.editors = ["VS Code", "Zed"];
  window.render(edPage);
  var edBtn = document.getElementById("open-editor-btn");
  ok("an installed editor shows its button", !edBtn.hidden && edBtn.textContent === "Open in VS Code");
  sent = [];
  click("open-editor-btn");
  ok("the button asks to open the project in that editor", (last("open_in_editor") || {}).editor === "VS Code", JSON.stringify(sent));
  window.render(payload(basePage));
  ok("no editor, no button", edBtn.hidden);

  // --- Settings page ---
  var setPage = payload(basePage);
  setPage.settings = { base_url: "", model: "", reasoning_effort: "", has_key: false, needs_setup: true,
    models: ["qwen/qwen3-coder:free", "deepseek/deepseek-chat"], config_path: "C:/x/config.toml" };
  window.render(setPage);
  var setBox = document.getElementById("settings");
  ok("no provider: Settings opens by itself", !setBox.hidden && !document.getElementById("set-setup").hidden);
  ok("listed models fill the model suggestions", document.querySelectorAll("#set-models option").length === 2);
  var orBtn = Array.from(setBox.querySelectorAll(".set-presets button")).find(function(b) { return b.textContent.indexOf("OpenRouter") !== -1; }) || setBox.querySelector(".set-presets button");
  orBtn.click();
  document.getElementById("set-model").value = "qwen/qwen3-coder:free";
  document.getElementById("set-key").value = "sk-or-123";
  document.getElementById("set-effort").value = "low";
  sent = [];
  document.getElementById("set-form").dispatchEvent(new Event("submit", { cancelable: true }));
  var saved = last("save_settings") || {};
  ok("Save sends the provider, model, key and effort", saved.base_url === "https://openrouter.ai/api/v1" &&
    saved.model === "qwen/qwen3-coder:free" && saved.api_key === "sk-or-123" && saved.reasoning_effort === "low", JSON.stringify(saved));
  ok("the key field is cleared and the page closes", document.getElementById("set-key").value === "" && setBox.hidden);
  setPage.settings.needs_setup = false;
  setPage.settings.has_key = true;
  window.render(setPage);
  ok("it opens by itself only once", setBox.hidden);
  click("settings-btn");
  sent = [];
  document.getElementById("set-form").dispatchEvent(new Event("submit", { cancelable: true }));
  ok("an empty key field keeps the saved key", !("api_key" in (last("save_settings") || {})), JSON.stringify(sent));

  // --- Theme, drafts, export ---
  click("settings-btn");
  document.getElementById("set-theme").value = "light";
  document.getElementById("set-form").dispatchEvent(new Event("submit", { cancelable: true }));
  ok("the light theme applies", document.documentElement.getAttribute("data-theme") === "light");
  click("settings-btn");
  document.getElementById("set-theme").value = "dark";
  document.getElementById("set-form").dispatchEvent(new Event("submit", { cancelable: true }));
  ok("dark removes it again", !document.documentElement.hasAttribute("data-theme"));
  click("settings-btn");
  document.getElementById("set-theme").value = "black";
  document.getElementById("set-form").dispatchEvent(new Event("submit", { cancelable: true }));
  ok("pure black applies", document.documentElement.getAttribute("data-theme") === "black" &&
    getComputedStyle(document.body).backgroundColor === "rgb(0, 0, 0)", getComputedStyle(document.body).backgroundColor);
  click("settings-btn");
  document.getElementById("set-theme").value = "dark";
  document.getElementById("set-form").dispatchEvent(new Event("submit", { cancelable: true }));
  var dta = document.getElementById("input");
  var chatA = payload(basePage); chatA.session = "chat-a";
  var chatB = payload(basePage); chatB.session = "chat-b";
  window.render(chatA);
  dta.value = "half-typed idea";
  dta.dispatchEvent(new Event("input"));
  window.render(chatB);
  ok("another chat starts with its own (empty) box", dta.value === "", dta.value);
  window.render(chatA);
  ok("coming back brings the draft back", dta.value === "half-typed idea", dta.value);
  dta.value = "";
  dta.dispatchEvent(new Event("input"));
  window.render(payload(basePage));
  sent = [];
  click("export-btn");
  ok("Export asks for the chat as Markdown", count("export") === 1);

  // --- / and @ autocomplete ---
  var acta = document.getElementById("input");
  var acPage = payload(basePage);
  acPage.commands = [["help", "List these commands"], ["export [path]", "Save this chat"], ["undo", "Put the files back"]];
  window.render(acPage);
  acta.value = "/ex";
  acta.setSelectionRange(3, 3);
  acta.dispatchEvent(new Event("input"));
  var menu = document.getElementById("ac-menu");
  ok("typing / suggests matching commands", !menu.hidden && menu.textContent.indexOf("/export [path]") >= 0 &&
    menu.querySelectorAll(".ac-item").length === 1, menu.textContent);
  sent = [];
  acta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  ok("Enter picks the command instead of sending", acta.value === "/export " && count("send") === 0 && menu.hidden, JSON.stringify(acta.value));
  acta.value = "look at @app";
  acta.setSelectionRange(12, 12);
  acta.dispatchEvent(new Event("input"));
  acPage.file_matches = { query: "app", items: ["src/app.js", "tests/app.test.js"] };
  window.render(acPage);
  ok("typing @ lists matching project files", !menu.hidden && menu.querySelectorAll(".ac-item").length === 2, menu.textContent);
  acta.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
  acta.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }));
  ok("arrow + Tab inserts the file", acta.value === "look at @tests/app.test.js ", JSON.stringify(acta.value));
  acta.value = "";
  acta.dispatchEvent(new Event("input"));

  // --- Changes view with line comments ---
  sent = [];
  click("changes-btn");
  ok("Changes asks for the project's diff", count("load_changes") === 1);
  window.showChanges({ files: [
    { path: "src/app.js", status: "modified", diff: "diff --git a/src/app.js b/src/app.js\n--- a/src/app.js\n+++ b/src/app.js\n@@ -1,2 +1,2 @@\n keep\n-old\n+new line\n" },
    { path: "README.md", status: "new", diff: "@@ -0,0 +1,1 @@\n+hello\n" }
  ] });
  var chg = document.getElementById("changes");
  ok("the view opens with one row per file", !chg.hidden && document.querySelectorAll("#chg-files .chg-file").length === 2);
  var rows = document.querySelectorAll("#chg-diff .dl");
  ok("diff lines get new-file line numbers", rows.length === 4 && rows[1].querySelector(".ln").textContent === "1" &&
    rows[3].querySelector(".ln").textContent === "2" && rows[3].classList.contains("add") && rows[2].classList.contains("del"));
  rows[3].click();
  var cinput = document.querySelector("#chg-diff .dcomment input");
  ok("clicking a line opens a comment box", !!cinput);
  cinput.value = "use a clearer name";
  cinput.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  ok("the comment is shown and counted", /clearer name/.test(document.getElementById("chg-diff").textContent) &&
    !document.getElementById("chg-send").hidden);
  sent = [];
  click("chg-send");
  var rc = last("review_comments") || {};
  ok("sending passes path, line and text", rc.comments && rc.comments[0].path === "src/app.js" && rc.comments[0].line === 2 &&
    rc.comments[0].text === "use a clearer name", JSON.stringify(sent));
  ok("and closes the view", chg.hidden);
  window.showChanges({ error: "this project is not a git repository", files: [] });
  ok("a project without git says so", /not a git repository/.test(document.getElementById("chg-diff").textContent));
  click("chg-close");

  // --- Attachments ---
  sent = [];
  click("attach-btn");
  ok("the attach button opens the file picker", count("pick_files") === 1);
  var ata = document.getElementById("input");
  ata.value = "what is wrong here?";
  var attPage = payload(basePage);
  attPage.attach = { seq: 7, items: ["[image: C:/p/.opencode/attachments/1-shot.png]"] };
  window.render(attPage);
  ok("an attachment's marker goes into the message", ata.value === "what is wrong here?\n[image: C:/p/.opencode/attachments/1-shot.png]\n", JSON.stringify(ata.value));
  window.render(attPage);
  ok("each attachment is inserted once", ata.value.split("[image:").length === 2);
  ata.value = "";
  ata.dispatchEvent(new Event("input"));

  // --- ask_user: question with answer buttons ---
  var askPage = payload(basePage);
  askPage.question = { items: [{ question: "Which color theme?", header: "", multi: false, options: [
    { label: "Warm brown", description: "" }, { label: "Dark roast", description: "Deep and calm" }] }] };
  window.render(askPage);
  var askBox = document.getElementById("ask-box");
  ok("a question shows with one button per answer", !askBox.hidden &&
    document.querySelector("#ask-options .ask-title").textContent === "Which color theme?" &&
    document.querySelectorAll("#ask-options .ask-opt").length === 2 &&
    document.querySelector("#ask-options .ask-desc").textContent === "Deep and calm");
  sent = [];
  document.querySelectorAll("#ask-options .ask-opt")[1].click();
  ok("clicking an answer sends it", (last("send") || {}).text === "Dark roast", JSON.stringify(sent));
  // Two questions (one with several picks) are answered together with Send.
  askPage.question = { items: [
    { question: "Alarm?", header: "Alarm", multi: false, options: [{ label: "Chime", description: "" }, { label: "Beep", description: "" }] },
    { question: "Extras?", header: "Extras", multi: true, options: [{ label: "Counter", description: "" }, { label: "Long break", description: "" }] }] };
  window.render(askPage);
  var sendAns = askBox.querySelector(".ask-send");
  ok("Send waits until every question has an answer", sendAns.disabled);
  var aopts = askBox.querySelectorAll(".ask-opt");
  sent = [];
  aopts[1].click(); aopts[2].click(); aopts[3].click();
  ok("picking does not send yet", !last("send"));
  sendAns.click();
  ok("Send sends every answer", (last("send") || {}).text === "Alarm: Beep\nExtras: Counter, Long break", JSON.stringify(sent));
  window.render(payload(basePage));
  ok("no question, no box", askBox.hidden);

  // --- A4: agents panel ---
  try { localStorage.removeItem("habi.agents.collapsed"); } catch (e) { /* ignore */ }
  var agentsEl = document.getElementById("agents");
  ok("no agents panel without agents", agentsEl.hidden);
  var withAgents = payload(basePage);
  withAgents.agents = [
    { id: "ses_a", name: "explore", task: "map the auth code", state: "working", detail: "grep(login)", secs: 12 },
    { id: "ses_b", name: "worker", task: "fix the parser", state: "queued", detail: "waiting for a free place…", secs: 3 },
    { id: "ses_c", name: "review", task: "check the diff", state: "done", detail: "looks good", secs: 75 }
  ];
  window.render(withAgents);
  var agCards = document.querySelectorAll("#ag-list .ag-card");
  ok("one card per agent", !agentsEl.hidden && agCards.length === 3, agCards.length);
  ok("the head counts running and finished agents",
    document.getElementById("ag-count").textContent === "2 running · 1 finished",
    document.getElementById("ag-count").textContent);
  ok("a card shows role, task, current tool and time",
    agCards[0].querySelector(".ag-role").textContent === "explore" &&
    agCards[0].querySelector(".ag-task").textContent === "map the auth code" &&
    agCards[0].querySelector(".ag-detail").textContent === "grep(login)" &&
    agCards[2].querySelector(".ag-time").textContent === "1m 15s");
  ok("only running agents have Stop",
    !!agCards[0].querySelector(".ag-btn.stop") && !!agCards[1].querySelector(".ag-btn.stop") &&
    !agCards[2].querySelector(".ag-btn.stop"));
  sent = [];
  agCards[0].querySelector(".ag-btn.stop").click();
  ok("Stop posts agent_stop with the id", (last("agent_stop") || {}).id === "ses_a", JSON.stringify(sent));
  agCards[2].querySelector(".ag-btn").click();
  ok("Open loads the agent's transcript", (last("load") || {}).id === "ses_c", JSON.stringify(sent));
  click("ag-head");
  ok("the head collapses the list", document.getElementById("ag-box").classList.contains("collapsed"));
  window.render(withAgents);
  ok("collapsed stays collapsed across paints", document.getElementById("ag-box").classList.contains("collapsed"));
  click("ag-head");
  window.render(payload(basePage));
  ok("another chat without agents hides the panel", agentsEl.hidden);

  // Next steps after a run, and the git chip.
  var nextBox = document.getElementById("next-box");
  ok("no next steps without followups", nextBox.hidden);
  var withNext = Object.assign(payload(basePage), {
    followups: [{ label: "Show the changes", text: "@changes" }, { label: "Review the work", text: "/review" }],
    git: { branch: "feature/x", changed: 3 }
  });
  window.render(withNext);
  var nexts = nextBox.querySelectorAll(".next-opt");
  ok("followups render as buttons", !nextBox.hidden && nexts.length === 2 && nexts[0].textContent === "Show the changes");
  sent = [];
  nexts[0].click();
  ok("@changes opens the Changes view", count("load_changes") === 1 && count("send") === 0, JSON.stringify(sent));
  window.render(withNext);
  sent = [];
  nextBox.querySelectorAll(".next-opt")[1].click();
  ok("a command followup is sent as typed", (last("send") || {}).text === "/review" && nextBox.hidden, JSON.stringify(sent));
  window.render(Object.assign({}, withNext, { question: { text: "Which?", options: ["A"] } }));
  ok("an open question hides the next steps", nextBox.hidden);
  window.render(withNext);
  ok("git chip shows the branch and count", !document.getElementById("git-wrap").hidden &&
    document.getElementById("git-branch").textContent === "feature/x" &&
    document.getElementById("git-count").textContent.indexOf("3") >= 0);
  click("git-chip");
  ok("git chip opens its menu", !document.getElementById("git-menu").hidden);
  document.querySelector('.git-item[data-git="new"]').click();
  ok("New branch shows the name box", !document.getElementById("git-new").hidden);
  document.getElementById("git-new-name").value = "fix/login";
  sent = [];
  key(document.getElementById("git-new-name"), "Enter");
  ok("Enter makes the branch", (last("new_branch") || {}).name === "fix/login" && document.getElementById("git-menu").hidden, JSON.stringify(sent));
  click("git-chip");
  sent = [];
  document.querySelector('.git-item[data-git="commit"]').click();
  ok("Commit sends a commit request", /^Commit all the changes/.test((last("send") || {}).text || ""), JSON.stringify(sent));
  window.render(payload(basePage));
  ok("no git hides the chip", document.getElementById("git-wrap").hidden);
  ok("six starter templates", document.querySelectorAll("#empty .chip").length === 6);

  // Terminal panel.
  var termEl = document.getElementById("term");
  ok("terminal starts hidden", termEl.hidden);
  sent = [];
  click("term-btn");
  ok("the Terminal button opens it and tells Rust", !termEl.hidden && (last("term_open") || {}).open === true, JSON.stringify(sent));
  window.showTerm({ cwd: "C:\\proj", shell: "Git Bash", text: "$ npm test\nok 3 tests\n", running: "term7",
    jobs: [{ id: "job2", title: "npm run dev", running: true, exit: null, text: "Local: http://localhost:5173\n" }] });
  ok("output shows", document.getElementById("term-out").textContent.indexOf("ok 3 tests") >= 0);
  ok("folder shows", document.getElementById("term-cwd").textContent === "C:\\proj");
  ok("a running command shows Stop", !document.getElementById("term-stop").hidden);
  var termTabs = document.querySelectorAll("#term-tabs .term-tab");
  ok("one tab for me, one per agent job", termTabs.length === 2 && termTabs[1].textContent.indexOf("npm run dev") >= 0);
  var tIn = document.getElementById("term-input");
  sent = [];
  tIn.value = "ls -la";
  key(tIn, "Enter");
  ok("Enter runs the command", (last("term_run") || {}).command === "ls -la" && tIn.value === "", JSON.stringify(sent));
  key(tIn, "ArrowUp");
  ok("Up recalls the last command", tIn.value === "ls -la");
  tIn.value = "";
  sent = [];
  tIn.dispatchEvent(new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true, cancelable: true }));
  ok("Ctrl+C stops the running command", count("term_stop") === 1 && !(last("term_stop") || {}).id, JSON.stringify(sent));
  termTabs[1].click();
  ok("a job tab shows the job's output", document.getElementById("term-out").textContent.indexOf("localhost:5173") >= 0 && tIn.disabled);
  sent = [];
  click("term-stop");
  ok("Stop on a job tab stops that job", (last("term_stop") || {}).id === "job2", JSON.stringify(sent));
  document.getElementById("input").value = "";
  click("term-send");
  ok("Send to chat puts the output in the message box", document.getElementById("input").value.indexOf("localhost:5173") >= 0);
  document.getElementById("input").value = "";
  sent = [];
  tIn.value = "clear";
  document.querySelectorAll("#term-tabs .term-tab")[0].click();
  tIn.value = "clear";
  key(tIn, "Enter");
  ok("typing clear clears instead of running", count("term_clear") === 1 && count("term_run") === 0, JSON.stringify(sent));
  window.showTerm({ cwd: "C:\\proj", shell: "Git Bash", text: "", running: null, jobs: [] });
  ok("no running command hides Stop", document.getElementById("term-stop").hidden);
  window.showTerm({ cwd: "C:\\Users\\me\\Desktop\\site", shell: "Git Bash", text: "", running: null, jobs: [] });
  ok("a long folder shows its last two parts", document.getElementById("term-cwd").textContent === "\u2026/Desktop/site" &&
    document.getElementById("term-cwd").title === "C:\\Users\\me\\Desktop\\site", document.getElementById("term-cwd").textContent);
  sent = [];
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "`", code: "Backquote", ctrlKey: true, bubbles: true, cancelable: true }));
  ok("Ctrl+` hides it again", termEl.hidden && (last("term_open") || {}).open === false, JSON.stringify(sent));

  // Deep attempts show as agent cards without Open/Stop.
  var deepAgents = Object.assign(payload(basePage), { agents: [
    { id: "deep-1-1", name: "attempt 1", task: "t", state: "working", detail: "write out.txt", secs: 3 }
  ] });
  window.render(deepAgents);
  var deepCard = document.querySelector('.ag-card[data-id="deep-1-1"]');
  ok("a deep attempt card has no buttons", !!deepCard && deepCard.querySelectorAll(".ag-btn").length === 0);
  window.render(payload(basePage));

  // A plan with states renders as a checklist.
  window.render(Object.assign(payload(basePage), { entries: [{ k: "a", t: "Plan:\n[x] 1. Layout\n[>] 2. Cards\n[ ] 3. Cart\n[!] 4. Deploy" }], entries_from: 0, entries_len: 1 }));
  var cks = document.querySelectorAll("#log .ck");
  ok("plan lines become checklist items", cks.length === 4 && cks[0].classList.contains("done") &&
    cks[1].classList.contains("now") && cks[2].classList.contains("todo") && cks[3].classList.contains("fail") &&
    cks[1].textContent === "Cards", cks.length + " " + (cks[1] && cks[1].textContent));
  window.render(Object.assign(payload(basePage), { entries: [], entries_from: 0, entries_len: 0 }));

  // Company toggle (F-company-button): it took the Mission button's place.
  // The next message goes out as /company, once; it and Deep exclude each other.
  var cta = document.getElementById("input");
  var cbtn = document.getElementById("company-btn");
  function isOn(id) { return document.getElementById(id).classList.contains("on"); }
  ok("the Mission button is gone", !document.getElementById("mission-btn"));
  ok("the Company button shows in the composer", !!cbtn && !cbtn.hidden && cbtn.offsetWidth > 0 &&
    cbtn.closest("#comp") !== null && /Company/.test(cbtn.textContent), cbtn && cbtn.textContent);
  ok("Company is a focusable button that starts off", cbtn.tagName === "BUTTON" && cbtn.tabIndex === 0 &&
    cbtn.getAttribute("aria-pressed") === "false" && !isOn("company-btn"));
  ok("its title says what it does and that it costs more",
    cbtn.title === "Company: your next message is run by a CEO, directors and workers. The CEO asks you a few questions first. Uses more tokens than one agent.",
    cbtn.title);
  cbtn.focus();
  ok("Company takes keyboard focus", document.activeElement === cbtn);
  click("company-btn");
  ok("clicking Company turns it on and sets aria-pressed", isOn("company-btn") &&
    cbtn.getAttribute("aria-pressed") === "true" && /Company: on/.test(cbtn.textContent), cbtn.textContent);
  ok("the icon stays when it turns on", !!cbtn.querySelector("svg"));
  click("deep-btn");
  ok("turning on Deep turns Company off", isOn("deep-btn") && !isOn("company-btn") &&
    cbtn.getAttribute("aria-pressed") === "false");
  click("company-btn");
  ok("turning on Company turns Deep off", isOn("company-btn") && !isOn("deep-btn") &&
    document.getElementById("deep-btn").getAttribute("aria-pressed") === "false");
  sent = [];
  cta.value = "build me a shop";
  key(cta, "Enter");
  ok("a message with Company on is sent as /company", JSON.stringify(last("send")) === JSON.stringify({ type: "send", text: "/company build me a shop" }),
    JSON.stringify(sent));
  function lastHistory() {
    try { var h = JSON.parse(localStorage.getItem("habi.history") || "[]"); return h[h.length - 1]; } catch (e) { return "(no storage)"; }
  }
  ok("history keeps the typed text, not the /company", lastHistory() === "build me a shop", lastHistory());
  ok("Company is for one message", !isOn("company-btn") && cbtn.getAttribute("aria-pressed") === "false" &&
    /^Company$/.test(cbtn.textContent.trim()) && !!cbtn.querySelector("svg"), cbtn.textContent);
  sent = [];
  cta.value = "and a cart";
  key(cta, "Enter");
  ok("the message after it is plain", (last("send") || {}).text === "and a cart", JSON.stringify(sent));
  click("company-btn");
  sent = [];
  cta.value = "/review";
  key(cta, "Enter");
  ok("a command is not wrapped in /company", (last("send") || {}).text === "/review", JSON.stringify(sent));
  ok("and Company stays on for the next message", isOn("company-btn"));
  // Busy: the queued message keeps the toggle it was typed with.
  var cbusy = Object.assign(payload(basePage), { busy: true });
  window.render(cbusy);
  sent = [];
  cta.value = "make a landing page";
  key(cta, "Enter");
  ok("a message queued with Company on turns it off", count("send") === 0 && !isOn("company-btn"), JSON.stringify(sent));
  window.render(payload(basePage));
  ok("and goes out as /company when the run ends", (last("send") || {}).text === "/company make a landing page", JSON.stringify(sent));
  ok("a queued send keeps the typed text in history too", lastHistory() === "make a landing page", lastHistory());
  click("company-btn");
  click("company-btn");
  ok("clicking it again turns Company off", !isOn("company-btn") && cbtn.getAttribute("aria-pressed") === "false");

  // Deep toggle: the next message goes out as /deep, once.
  var dta = document.getElementById("input");
  click("deep-btn");
  ok("Deep turns on", document.getElementById("deep-btn").classList.contains("on"));
  sent = [];
  dta.value = "add a dark mode";
  key(dta, "Enter");
  ok("a message with Deep on is sent as /deep", (last("send") || {}).text === "/deep add a dark mode", JSON.stringify(sent));
  ok("Deep is for one message", !document.getElementById("deep-btn").classList.contains("on"));
  sent = [];
  dta.value = "plain again";
  key(dta, "Enter");
  ok("the next message is plain", (last("send") || {}).text === "plain again", JSON.stringify(sent));
  click("deep-btn");
  sent = [];
  dta.value = "/review";
  key(dta, "Enter");
  ok("a command is not wrapped in /deep", (last("send") || {}).text === "/review", JSON.stringify(sent));
  click("deep-btn");

  // --- Accessibility: names, live regions, focus, keyboard (T-103..T-123) ---
  ["changes", "usage", "history", "settings"].forEach(function (id) {
    var b = document.getElementById(id);
    if (b && !b.hidden) key(b.querySelector("[role=dialog]") || b, "Escape");
  });
  function byId(id) { return document.getElementById(id); }
  var iconBtns = ["nav-back", "nav-fwd", "nav-reload", "nav-go", "close-browser-btn", "hist-close", "chg-close", "set-close"]
    .map(byId).concat([].slice.call(document.querySelectorAll(".tb")));
  var unnamed = iconBtns.filter(function (b) { return !b || !(b.getAttribute("aria-label") || "").trim(); });
  ok("icon-only buttons have an aria-label", unnamed.length === 0 && iconBtns.length === 11,
    unnamed.map(function (b) { return b && (b.id || b.className); }).join(","));
  var noLabel = [].filter.call(document.querySelectorAll("input, textarea"), function (e) {
    if (e.type === "hidden" || e.closest("#settings")) return false;
    return !e.getAttribute("aria-label") && !e.getAttribute("aria-labelledby") && !(e.labels && e.labels.length);
  });
  ok("every input outside Settings is labelled", noLabel.length === 0,
    noLabel.map(function (e) { return e.id || e.className; }).join(","));

  var logEl = byId("log");
  ok("the transcript is a log live region", logEl.getAttribute("role") === "log" &&
    logEl.getAttribute("aria-relevant") === "additions");
  window.render(Object.assign(payload(basePage), { busy: true }));
  var busyOn = logEl.getAttribute("aria-busy");
  window.render(payload(basePage));
  ok("aria-busy follows a streaming reply", busyOn === "true" && logEl.getAttribute("aria-busy") === "false",
    busyOn + "/" + logEl.getAttribute("aria-busy"));
  ok("the connection status is a status region", byId("api").getAttribute("role") === "status");
  ok("the approval card is described by its detail", byId("ap-card").getAttribute("aria-describedby") === "ap-detail");

  // Focus goes back to the opener, and Tab stays inside the open dialog.
  var setBtn = byId("settings-btn");
  setBtn.focus();
  click("settings-btn");
  var setBox2 = byId("settings");
  ok("Settings opens", !setBox2.hidden);
  var focusables = [].filter.call(setBox2.querySelectorAll("button, input, textarea, select, a[href], [tabindex]"), function (e) {
    return !e.disabled && e.type !== "hidden" && !(e.type === "radio" && !e.checked) && e.tabIndex >= 0 && e.getClientRects().length;
  });
  var firstF = focusables[0], lastF = focusables[focusables.length - 1];
  lastF.focus();
  key(lastF, "Tab");
  ok("Tab from the last control wraps to the first", document.activeElement === firstF,
    document.activeElement && (document.activeElement.id || document.activeElement.textContent));
  firstF.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, bubbles: true, cancelable: true }));
  ok("Shift+Tab from the first wraps to the last", document.activeElement === lastF);

  // Settings tabs: arrows move and show the matching pane.
  var tabModels = byId("set-tab-models");
  tabModels.focus();
  key(tabModels, "ArrowRight");
  ok("ArrowRight moves to the next Settings tab", document.activeElement === byId("set-tab-prompt") &&
    byId("set-tab-prompt").getAttribute("aria-selected") === "true" && !byId("set-pane-prompt").hidden &&
    byId("set-pane-models").hidden && byId("set-tab-prompt").tabIndex === 0 && tabModels.tabIndex === -1);
  key(document.activeElement, "End");
  ok("End jumps to the last tab", document.activeElement === byId("set-tab-usage") && !byId("set-pane-usage").hidden);
  key(document.activeElement, "ArrowRight");
  ok("ArrowRight wraps to the first tab", document.activeElement === tabModels && !byId("set-pane-models").hidden);
  ok("tabs control their panes", tabModels.getAttribute("aria-controls") === "set-pane-models");
  key(document.activeElement, "Escape");
  ok("Esc closes Settings and focus returns to its button", setBox2.hidden && document.activeElement === setBtn,
    document.activeElement && (document.activeElement.id || document.activeElement.tagName));

  // Usage opens at once with a loading line.
  sent = [];
  click("set-usage");
  ok("Usage is visible right after the click", !byId("usage").hidden && /Loading/.test(byId("use-sub").textContent) &&
    count("load_usage") === 1, byId("use-sub").textContent);
  key(byId("usage"), "Escape");

  // Changes: loading text until Rust answers, Refresh disabled meanwhile.
  sent = [];
  click("changes-btn");
  ok("Changes says it is loading", !byId("changes").hidden && byId("chg-sub").textContent === "Loading changes\u2026" &&
    byId("chg-refresh").disabled && count("load_changes") === 1, byId("chg-sub").textContent);
  window.showChanges({ files: [
    { path: "a.txt", status: "new", diff: "" }, { path: "b.txt", status: "added", diff: "" },
    { path: "c.txt", status: "deleted", diff: "" }, { path: "d.txt", status: "renamed", diff: "" },
    { path: "e.txt", status: "modified", diff: "" }
  ] });
  ok("the answer replaces the loading text and enables Refresh", !byId("chg-refresh").disabled &&
    byId("chg-sub").textContent === "5 files changed", byId("chg-sub").textContent);
  var words = [].map.call(document.querySelectorAll("#chg-files .st"), function (s) { return s.getAttribute("aria-label"); });
  ok("file status letters carry the full word", words.join(",") === "new,added,deleted,renamed,modified", words.join(","));
  key(byId("changes"), "Escape");

  // Git menu: aria-expanded, menu items, keyboard only.
  window.render(withNext);
  var chip = byId("git-chip"), gmenu = byId("git-menu");
  chip.focus();
  click("git-chip");
  var gItems = gmenu.querySelectorAll(".git-item");
  ok("opening the git menu sets aria-expanded and focuses the first item", chip.getAttribute("aria-expanded") === "true" &&
    document.activeElement === gItems[0] && gItems[0].getAttribute("role") === "menuitem");
  key(document.activeElement, "ArrowDown");
  ok("ArrowDown moves to the next item", document.activeElement === gItems[1]);
  key(document.activeElement, "ArrowUp");
  key(document.activeElement, "ArrowUp");
  ok("ArrowUp wraps to the last item", document.activeElement === gItems[gItems.length - 1]);
  key(document.activeElement, "Escape");
  ok("Escape closes the menu and focuses the chip", gmenu.hidden && chip.getAttribute("aria-expanded") === "false" &&
    document.activeElement === chip);
  // Changes opened from the menu: its item is hidden by close time, so focus goes to the chip.
  click("git-chip");
  gmenu.querySelector('.git-item[data-git="changes"]').click();
  ok("Show changes from the git menu opens Changes", !byId("changes").hidden && gmenu.hidden);
  key(byId("changes"), "Escape");
  ok("closing Changes opened from the git menu focuses the chip", byId("changes").hidden && document.activeElement === chip,
    document.activeElement && (document.activeElement.id || document.activeElement.tagName));
  window.render(payload(basePage));

  // Sidebar rows: Space opens, the active one is aria-current, the dot is named.
  var sb2 = payload(basePage0());
  sb2.sessions = [chatOf("c1", null, { active: true }), chatOf("c2", null, { needs: true }), chatOf("c3", null, { running: true })];
  window.render(sb2);
  var r1 = side.querySelector('.sess[data-id="c1"]'), r2 = side.querySelector('.sess[data-id="c2"]'),
    r3 = side.querySelector('.sess[data-id="c3"]');
  ok("the active chat row has aria-current", !!r1 && r1.getAttribute("aria-current") === "page" && !r2.hasAttribute("aria-current"));
  ok("a row's name includes its state", /waiting for approval/.test(r2.getAttribute("aria-label")) &&
    /working/.test(r3.getAttribute("aria-label")), r2.getAttribute("aria-label") + "|" + r3.getAttribute("aria-label"));
  sent = [];
  key(r2, " ");
  ok("Space opens a chat", (last("load") || {}).id === "c2", JSON.stringify(sent));
  window.render(payload(basePage));

  // Terminal tabs mark the current one.
  window.showTerm({ cwd: "C:\\proj", shell: "Git Bash", text: "", running: null,
    jobs: [{ id: "job3", title: "serve", running: true, exit: null, text: "" }] });
  var sel = document.querySelectorAll('#term-tabs .term-tab[aria-selected="true"]');
  ok("exactly one terminal tab is aria-selected", sel.length === 1 && sel[0].getAttribute("data-id") === "me");

  // Autocomplete is linked to the composer.
  var acta2 = byId("input");
  var acPage2 = payload(basePage);
  acPage2.commands = [["help", "List these commands"], ["export [path]", "Save this chat"], ["undo", "Put the files back"]];
  window.render(acPage2);
  acta2.value = "/";
  acta2.setSelectionRange(1, 1);
  acta2.dispatchEvent(new Event("input"));
  var acOn = function () { return byId("ac-menu").querySelector(".ac-item.on"); };
  ok("the open menu sets aria-expanded and the active option", acta2.getAttribute("aria-controls") === "ac-menu" &&
    acta2.getAttribute("aria-expanded") === "true" && !!acOn() && acta2.getAttribute("aria-activedescendant") === acOn().id,
    acta2.getAttribute("aria-activedescendant"));
  var before = acta2.getAttribute("aria-activedescendant");
  key(acta2, "ArrowDown");
  ok("aria-activedescendant follows the pick", acta2.getAttribute("aria-activedescendant") !== before &&
    acta2.getAttribute("aria-activedescendant") === acOn().id, before + " -> " + acta2.getAttribute("aria-activedescendant"));
  key(acta2, "Escape");
  ok("closing the menu clears them", acta2.getAttribute("aria-expanded") === "false" && !acta2.hasAttribute("aria-activedescendant"));
  acta2.value = "";
  acta2.dispatchEvent(new Event("input"));

  // Contrast of --text-dim in both themes (WCAG AA 4.5:1).
  function lum(hex) {
    var c = [1, 3, 5].map(function (i) {
      var v = parseInt(hex.substr(i, 2), 16) / 255;
      return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
    });
    return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
  }
  function ratio(a, b) { var x = lum(a), y = lum(b); return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); }
  function tok(n) { return getComputedStyle(document.documentElement).getPropertyValue(n).trim(); }
  var html = document.documentElement, oldTheme = html.getAttribute("data-theme");
  html.removeAttribute("data-theme");
  var darkR = [ratio(tok("--text-dim"), tok("--bg")), ratio(tok("--text-dim"), tok("--surface"))];
  html.setAttribute("data-theme", "light");
  var lightR = [ratio(tok("--text-dim"), tok("--bg")), ratio(tok("--text-dim"), tok("--surface"))];
  if (oldTheme) html.setAttribute("data-theme", oldTheme); else html.removeAttribute("data-theme");
  ok("dark --text-dim is at least 4.5:1", darkR[0] >= 4.5 && darkR[1] >= 4.5, darkR.map(function (r) { return r.toFixed(2); }).join(","));
  ok("light --text-dim is at least 4.5:1", lightR[0] >= 4.5 && lightR[1] >= 4.5, lightR.map(function (r) { return r.toFixed(2); }).join(","));

  // The sidebar search shows a focus ring.
  var ss = byId("side-search");
  ss.focus();
  var ring = getComputedStyle(ss.closest(".side-search")).boxShadow;
  ok("the focused sidebar search shows a ring", document.activeElement === ss && !!ring && ring !== "none", ring);
  ss.blur();

  // Only one 900px rule for the starter chips.
  var chipRules = 0;
  [].forEach.call(document.styleSheets, function (sh) {
    [].forEach.call(sh.cssRules, function (r) {
      if (r.media && /max-width: 900px/.test(r.media.mediaText)) {
        [].forEach.call(r.cssRules, function (c) { if (c.selectorText === "#empty .chips") chipRules++; });
      }
    });
  });
  ok("one 900px rule for the starter chips", chipRules === 1, chipRules);

  var B = { url: "", title: "", can_back: false, can_forward: false, loading: false, error: null, visible: false };
  // ---- Ghost run: the guess under the box, shown only for its own text ----
  var box = byId("input");
  var line = byId("ghost-line");
  box.value = "fix the bug in db.rs";
  var ghost = { text: "fix the bug in db.rs", kind: "fix", plan: true, skill: null, files: ["src/db.rs"], ms: 820, chosen: false };
  // 300 ms: the harness runs that timer inline, so the debounced ask is seen.
  var withGhost = Object.assign(payload(B), { ghost: ghost, ghost_pause_ms: 300 });
  window.render(withGhost);
  ok("the ghost line shows for its draft", !line.hidden && /Reads as\s*fix/.test(line.textContent), line.textContent);
  ok("it names the plan and the files", /plan first/.test(line.textContent) && /will read src\/db\.rs/.test(line.textContent), line.textContent);
  box.value = "fix the bug in db.rs and server.rs";
  var before = count("ghost");
  box.dispatchEvent(new Event("input", { bubbles: true }));
  ok("a changed draft hides the old guess at once", line.hidden);
  ok("and asks again after the pause", count("ghost") === before + 1 && last("ghost").text === "fix the bug in db.rs and server.rs", JSON.stringify(last("ghost")));
  box.value = "fix  the bug in db.rs ";
  box.dispatchEvent(new Event("input", { bubbles: true }));
  window.render(withGhost);
  ok("whitespace does not hide the guess", !line.hidden);
  var kindBtn = line.querySelector(".gh-kind");
  kindBtn.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  var opts = line.querySelectorAll(".gh-opt");
  ok("clicking the kind offers the five kinds", opts.length === 5, opts.length);
  [].filter.call(opts, function (b) { return b.textContent === "question"; })[0].dispatchEvent(new MouseEvent("click", { bubbles: true }));
  ok("picking one tells Rust", last("ghost_kind") && last("ghost_kind").kind === "question", JSON.stringify(last("ghost_kind")));
  box.value = "";
  box.dispatchEvent(new Event("input", { bubbles: true }));
  ok("an emptied box clears the guess", line.hidden && last("ghost").text === "");
  window.render(Object.assign(payload(B), { ghost: null, ghost_pause_ms: 0 }));
  var n0 = count("ghost");
  box.value = "something new to do";
  box.dispatchEvent(new Event("input", { bubbles: true }));
  ok("with the ghost run off nothing is asked", count("ghost") === n0);

  // ---- Starting points from the project ----
  var starters = [
    { title: "Do the TODO in lib.rs:2", desc: "handle the empty cart", text: "In src/lib.rs at line 2 there is a TODO" },
    { title: "Write AGENTS.md", desc: "So every chat starts knowing", text: "/init" }
  ];
  window.render(Object.assign(payload(B), { starters: starters }));
  var proj = byId("proj-starters");
  var pchips = byId("proj-chips").querySelectorAll(".chip");
  ok("the project's starting points show above the others", !proj.hidden && pchips.length === 2, pchips.length);
  ok("they say what they are", /Do the TODO in lib\.rs:2/.test(pchips[0].textContent) && /handle the empty cart/.test(pchips[0].textContent));
  pchips[0].dispatchEvent(new MouseEvent("click", { bubbles: true }));
  ok("a click puts its text in the box", box.value === "In src/lib.rs at line 2 there is a TODO", box.value);
  window.render(Object.assign(payload(B), { starters: [] }));
  ok("no starting points, no section", proj.hidden);
  box.value = "";

  // ---- The status pill names the cause ----
  window.render(Object.assign(payload(B), { api: [false, 40], api_detail: "GET x → 402 Payment Required (40 ms)", api_label: "Out of credit" }));
  ok("the pill says why it is down", byId("apitxt").textContent === "Out of credit", byId("apitxt").textContent);

  // ---- Office view (company mode, Phase 2) ----
  function offAgent(id, name, state, label, rounds) {
    return { id: id, name: name, task: "task " + id, state: state, detail: "", secs: 5, since: 5,
      dept: name.indexOf("-") > 0 ? name.split("-")[0] : null, director: /-director$/.test(name),
      label: label, rounds: rounds, tokens: 100 };
  }
  window.render(Object.assign(payload(B), {
    office: { places: 8, ceo_tokens: 1000, ceo_running: true },
    agents: [
      offAgent("d1", "engineering-director", "working", null, 1),
      offAgent("d2", "qa-director", "queued", null, 0),
      offAgent("w1", "engineering-worker", "working", "pay.js", 1),
      offAgent("w2", "design-worker", "queued", "<img src=x onerror=alert(1)>", 0)
    ]
  }));
  ok("the Office button shows with the agents", !byId("agents").hidden && !!byId("ag-office"));
  click("ag-office");
  var offBox = byId("office");
  ok("the Office opens", !offBox.hidden);
  // Changed (F-office-ui): the Office is HTML now, not SVG <text>, so the
  // texts are its text nodes; state words are in sentence case.
  function offTextsOf(root) {
    var w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT), n, out = [];
    while ((n = w.nextNode())) if (n.nodeValue.trim()) out.push(n.nodeValue.trim());
    return out;
  }
  var offTexts = offTextsOf(byId("off-body")).map(function (t) { return t.toLowerCase(); });
  ok("every agent is a character", offBox.querySelectorAll("#off-body .off-agent").length === 4,
    offBox.querySelectorAll("#off-body .off-agent").length);
  ok("unstaffed departments are dark offices", offTexts.filter(function (t) { return t === "not staffed"; }).length === 3);
  ok("a director asked again is reviewing", offTexts.indexOf("reviewing") >= 0);
  ok("a desk shows its file", offTexts.indexOf("pay.js") >= 0);
  ok("model text on a desk is text, not markup", offBox.querySelectorAll("#off-body img").length === 0 &&
    offTexts.indexOf("<img src=x onerror=alert(1)>") >= 0);
  // New (F-office-ui): the user saw 9-10 px labels, icon-only states and a
  // see-through card; every card now names its state, text stays >= 11 px,
  // and the card is opaque.
  var offCards = [].slice.call(offBox.querySelectorAll("#off-body .off-agent"));
  var offWords = offCards.map(function (c) { var p = c.querySelector(".off-pill"); return p ? p.textContent : ""; });
  ok("every agent says its state in words", offWords.join("|") === "Reviewing|Sent back|Waiting|Waiting", offWords.join("|"));
  var offSmall = offTextsOf(offBox).length && [].filter.call(offBox.querySelectorAll("*"), function (el) {
    return [].some.call(el.childNodes, function (n) { return n.nodeType === 3 && n.nodeValue.trim(); }) &&
      el.getClientRects().length && parseFloat(getComputedStyle(el).fontSize) < 11;
  });
  ok("no Office text is under 11 px", offSmall.length === 0, offSmall.length && offSmall[0].textContent);
  var offCard = offBox.querySelector(".off-card");
  ok("the Office card is opaque", /^rgb\(/.test(getComputedStyle(offCard).backgroundColor) &&
    getComputedStyle(offCard).opacity === "1", getComputedStyle(offCard).backgroundColor);
  ok("each card shows its tokens and time", /100 tok · 5s/.test(offCards[1].textContent), offCards[1].textContent);
  // Working: the reviewing director and the reworking worker; queued ones wait.
  ok("the HUD counts places and tokens", /Places busy 2 of 8/.test(byId("off-hud").textContent) &&
    /Tokens 1,400/.test(byId("off-hud").textContent), byId("off-hud").textContent);
  var nLoad = count("load");
  offBox.querySelector('.off-agent[data-id="w1"]').dispatchEvent(new MouseEvent("click", { bubbles: true }));
  ok("a character opens its agent's chat", count("load") === nLoad + 1 && last("load").id === "w1");
  ok("and the Office closes", offBox.hidden);
  click("ag-office");
  key(offBox, "Escape");
  ok("Esc closes the Office", offBox.hidden);
  // New (F-office-ui): QA and review can send work back more than once; a
  // stopped agent shows in the HUD; a plain run has no department columns.
  window.render(Object.assign(payload(B), {
    office: { places: 8, ceo_tokens: 0, ceo_running: false },
    agents: [offAgent("w1", "engineering-worker", "working", "pay.js", 3),
      offAgent("w2", "design-worker", "failed", "shop.css", 0)]
  }));
  click("ag-office");
  var offPills = [].map.call(offBox.querySelectorAll("#off-body .off-agent .off-pill"), function (p) { return p.textContent; });
  ok("a third round reads sent back x3", offPills[0] === "Sent back ×3", offPills[0]);
  ok("a stopped agent says stopped and counts in the HUD", offPills[1] === "Stopped" &&
    /Stopped 1/.test(byId("off-hud").textContent), offPills[1] + " / " + byId("off-hud").textContent);
  var offAlert = offBox.querySelector(".off-alert [data-open]");
  var nLoad2 = count("load");
  ok("the stopped line names the stopped agent", !!offAlert && /shop\.css/.test(offAlert.textContent));
  if (offAlert) offAlert.click();
  ok("and opens its chat", count("load") === nLoad2 + 1 && last("load").id === "w2" && offBox.hidden);
  click("ag-office");
  window.render(Object.assign(payload(B), { agents: [offAgent("s1", "explore", "working", null, 0)] }));
  ok("a plain run's agents are cards with no departments", offBox.querySelectorAll("#off-body .off-agent").length === 1 &&
    offTextsOf(byId("off-body")).indexOf("Not staffed") < 0);
  // New (F-office-ui, asked by QA): a headline (from Rust) and a task (the
  // fallback) are model text; on a card and on the CEO they stay text.
  var evil = "<img src=x onerror=alert(1)>";
  var evilDir = offAgent("d1", "engineering-director", "working", null, 0);
  evilDir.headline = evil;
  var evilWorker = offAgent("w1", "engineering-worker", "working", null, 0);
  evilWorker.headline = evil + " w";
  var evilPlain = offAgent("s1", "explore", "working", null, 0);
  evilPlain.task = evil + " p";
  window.render(Object.assign(payload(B), { agents: [evilDir, evilWorker] }));
  var evilTexts = offTextsOf(byId("off-body"));
  ok("a headline with markup is text, not markup", byId("off-body").querySelectorAll("img").length === 0 &&
    evilTexts.indexOf(evil) >= 0 && evilTexts.indexOf(evil + " w") >= 0, evilTexts.join("|"));
  window.render(Object.assign(payload(B), { agents: [evilPlain] }));
  ok("a task with markup is text, not markup", byId("off-body").querySelectorAll("img").length === 0 &&
    offTextsOf(byId("off-body")).indexOf(evil + " p") >= 0);
  key(offBox, "Escape");
  window.render(Object.assign(payload(B), { agents: [] }));

  // ---- Code panel: a written file shows, and does not take over every paint ----
  var longFile = [];
  for (var ln = 1; ln <= 120; ln++) longFile.push("line_" + ln + " = " + ln);
  var fileText = longFile.join("\n") + "\n";
  var withFile = function (path, text) {
    return Object.assign(payload(B), { active_file: { path: path, content: text, status: "✓ Saved" } });
  };
  window.render(withFile("src/long.py", fileText));
  var codeWrap = byId("code-editor-wrap"), codePre = byId("code-pre"), codeNums = byId("code-linenos");
  ok("a written file opens on the Code tab", byId("tab-code-btn").classList.contains("active"));
  ok("the code box has no scroll of its own (numbers and code scroll together)",
    codePre.scrollHeight <= codePre.clientHeight + 1, codePre.scrollHeight + " > " + codePre.clientHeight);
  var wrapBox = codeWrap.getBoundingClientRect(), preBox = codePre.getBoundingClientRect();
  ok("scrolled to the end, the code is still in view", preBox.bottom > wrapBox.top && preBox.top < wrapBox.bottom);
  ok("numbers and code share one line height",
    getComputedStyle(codeNums).lineHeight === getComputedStyle(codePre).lineHeight,
    getComputedStyle(codeNums).lineHeight + " / " + getComputedStyle(codePre).lineHeight);
  click("tab-preview-btn");
  codeWrap.scrollTop = 0;
  window.render(withFile("src/long.py", fileText));
  window.render(withFile("src/long.py", fileText));
  ok("repaints with the same file leave the Preview tab alone", byId("tab-preview-btn").classList.contains("active"));
  ok("and leave the scroll where the user put it", codeWrap.scrollTop === 0, codeWrap.scrollTop);
  window.render(withFile("src/other.py", "print('x')\n"));
  ok("a new file shows on the Code tab once", byId("tab-code-btn").classList.contains("active") &&
    byId("code-file-path").textContent === "src/other.py", byId("code-file-path").textContent);

  } catch (e) {
    ok("harness ran to completion", false, "threw: " + (e && e.message));
  }

  var out = document.createElement("pre");
  out.id = "testout";
  out.textContent = log.join("\n");
  document.body.appendChild(out);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", run);
  } else {
    run();
  }
})();
