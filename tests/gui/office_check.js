// F-office-ui: the Office view checker (the autoresearch metric). FROZEN after
// the baseline commit: never edit it, or the scores stop being comparable.
//
// Load it into a copy of src/gui.html as <script nonce="habi-ui"> (the page's
// CSP refuses other scripts), then call officeCheck() in the page. It renders
// one fixed company payload, opens the Office and returns
// "score=N max=19 | details". Higher is better. Points:
//   (a) 3  one per theme (dark paper, black, light paper): every text node in
//          #office has contrast >= 4.5:1 against what is painted under it;
//   (b) 2  one per size (1280x800, 1024x700): no text renders under 11 px
//          (SVG text counts at its on-screen size, after the viewBox scale);
//   (c) 2  one per size: nothing in the Office card leaves the card or makes a
//          horizontal scroll, and the card fits the window;
//   (d) 3  one per theme: the card is fully opaque (background alpha 1,
//          opacity 1 up to #office);
//   (e) 9  one per agent: its .off-agent[data-id] shows a readable (>= 11 px,
//          on screen) word that names its state.
// The sizes are simulated by giving #office (position: fixed) an explicit
// width and height, so layout that follows the container width is measured;
// @media queries would not be.
// officeDemo(theme) renders the same payload and opens the Office, for
// screenshots ("" or null = dark paper, "black", "light").
(function () {
  function A(id, name, state, label, rounds, tok) {
    return { id: id, name: name, task: "Build the " + name.replace(/-/g, " ") + " part of the store", state: state,
      detail: "editing src/cart.js", secs: 42, since: 42,
      dept: name.indexOf("-") > 0 ? name.split("-")[0] : null, director: /-director$/.test(name),
      label: label, rounds: rounds, tokens: tok };
  }
  function payload() {
    return { office: { places: 8, ceo_tokens: 12400, ceo_running: true }, agents: [
      A("d1", "product-director", "done", null, 1, 3100), A("d2", "engineering-director", "working", null, 2, 5200),
      A("d3", "design-director", "done", null, 1, 2100), A("d4", "qa-director", "queued", null, 0, 0),
      A("w1", "engineering-worker", "working", "cart.js", 1, 8800), A("w2", "engineering-worker", "done", "api/orders.rs", 1, 6100),
      A("w3", "design-worker", "working", "styles.css", 2, 4300), A("w4", "engineering-worker", "queued", "checkout.html", 0, 0),
      A("w5", "product-worker", "stopped", "README.md", 1, 900)] };
  }
  var THEMES = [null, "black", "light"];
  var SIZES = [[1280, 800], [1024, 700]];

  function setTheme(t) {
    if (t) document.documentElement.setAttribute("data-theme", t);
    else document.documentElement.removeAttribute("data-theme");
  }
  function openIt() {
    window.render(payload());
    var office = document.getElementById("office");
    if (office.hidden) document.getElementById("ag-office").click();
    return office;
  }
  window.officeDemo = function (theme) { setTheme(theme || null); openIt(); return "ok"; };

  // Any CSS colour to [r, g, b, a] (0-255, a 0-1), through a 1x1 canvas.
  var cv = document.createElement("canvas");
  cv.width = cv.height = 1;
  var cx = cv.getContext("2d", { willReadFrequently: true });
  function rgba(str) {
    if (!str || str === "none" || str === "transparent") return [0, 0, 0, 0];
    if (/^url\(/.test(str)) return null;
    cx.clearRect(0, 0, 1, 1);
    cx.fillStyle = "rgba(0,0,0,0)";
    cx.fillStyle = str;
    cx.fillRect(0, 0, 1, 1);
    var d = cx.getImageData(0, 0, 1, 1).data;
    return [d[0], d[1], d[2], d[3] / 255];
  }
  function over(top, under) { // top composited over an opaque `under`
    var a = top[3];
    return [top[0] * a + under[0] * (1 - a), top[1] * a + under[1] * (1 - a), top[2] * a + under[2] * (1 - a), 1];
  }
  function lum(c) {
    var f = function (v) { v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
    return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2]);
  }
  function ratio(a, b) {
    var x = lum(a), y = lum(b);
    return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
  }
  var SHAPES = { rect: 1, circle: 1, ellipse: 1, path: 1, polygon: 1 };
  var SVGNS = "http://www.w3.org/2000/svg";

  // The colour painted under point (x, y): SVG shapes' fill and HTML
  // backgrounds (SVG text is skipped). null = unknown (a gradient or pattern).
  function backdrop(x, y) {
    var stack = document.elementsFromPoint(x, y);
    var layers = [];
    for (var i = 0; i < stack.length; i++) {
      var el = stack[i];
      var cs = getComputedStyle(el);
      var op = parseFloat(cs.opacity);
      var c;
      if (el.namespaceURI === SVGNS && el.tagName.toLowerCase() !== "svg") {
        if (!SHAPES[el.tagName.toLowerCase()]) continue;
        c = rgba(cs.fill);
        if (c === null) return null;
        c[3] *= parseFloat(cs.fillOpacity) * op;
      } else {
        if (cs.backgroundImage && cs.backgroundImage !== "none") return null;
        c = rgba(cs.backgroundColor);
        c[3] *= op;
      }
      if (c[3] <= 0) continue;
      layers.push(c);
      if (c[3] >= 0.999) break;
    }
    var base = [255, 255, 255, 1];
    if (!layers.length || layers[layers.length - 1][3] < 0.999) base = [0, 0, 0, 1];
    for (var j = layers.length - 1; j >= 0; j--) base = over(layers[j], base);
    return base;
  }

  // Every rendered text node under `root`: its element, colour, on-screen
  // font size and first line box.
  function texts(root) {
    var out = [];
    var walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    var n;
    while ((n = walk.nextNode())) {
      if (!n.nodeValue.trim()) continue;
      var el = n.parentElement;
      var tag = el.tagName.toLowerCase();
      if (tag === "title" || tag === "style" || tag === "script") continue;
      var r = document.createRange();
      r.selectNodeContents(n);
      var rects = r.getClientRects();
      if (!rects.length || rects[0].width < 0.5) continue;
      var cs = getComputedStyle(el);
      if (cs.visibility === "hidden") continue;
      var svg = el.namespaceURI === SVGNS;
      var px = parseFloat(cs.fontSize);
      if (svg) {
        var m = el.getScreenCTM();
        if (m) px *= Math.sqrt(m.a * m.a + m.b * m.b);
      }
      out.push({ node: n, el: el, text: n.nodeValue.trim(), color: svg ? cs.fill : cs.color, px: px, range: r });
    }
    return out;
  }
  function onScreen(t) {
    t.el.scrollIntoView({ block: "nearest", inline: "nearest" });
    var b = t.range.getClientRects()[0];
    if (!b) return null;
    var x = b.left + b.width / 2, y = b.top + b.height / 2;
    if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) return null;
    return [x, y];
  }
  function stateWord(a) {
    if (a.state === "failed" || a.state === "stopped") return /stopped|failed/i;
    if (a.state === "done") return /\bdone\b/i;
    if (a.state === "queued") return /waiting|queued/i;
    if (a.rounds > 0) return a.director ? /reviewing/i : /sent back|fixing|rework/i;
    return /working|checking/i;
  }
  function short(s) { return String(s).slice(0, 30); }

  window.officeCheck = function () {
    var root = document.documentElement;
    var oldTheme = root.getAttribute("data-theme");
    var office = openIt();
    var oldStyle = office.getAttribute("style");
    var card = office.querySelector('[role="dialog"]') || office.firstElementChild;
    // Hit-testing must see every painted layer, also pointer-events: none ones.
    var pe = document.createElement("style");
    pe.textContent = "#office, #office * { pointer-events: auto !important; }";
    document.head.appendChild(pe);
    var score = 0, notes = [];
    function size(w, h) {
      office.style.cssText = "inset:auto;left:0;top:0;right:auto;bottom:auto;width:" + w + "px;height:" + h + "px";
    }
    try {
      // (a) and (d): per theme, at 1280x800.
      size(SIZES[0][0], SIZES[0][1]);
      THEMES.forEach(function (t) {
        setTheme(t);
        var name = t || "dark";
        var worst = 99, what = "", bad = 0;
        texts(card).forEach(function (x) {
          var p = onScreen(x);
          var fg = rgba(x.color), bg = p && backdrop(p[0], p[1]);
          var c = !p || !bg || !fg ? 0 : ratio(fg[3] < 1 ? over(fg, bg) : fg, bg);
          if (c < 4.5) bad++;
          if (c < worst) { worst = c; what = short(x.text); }
        });
        if (!bad) score++;
        notes.push("contrast " + name + ": " + (bad ? bad + " below 4.5, " : "ok, ") + "min " + worst.toFixed(2) + " '" + what + "'");
        var bgc = rgba(getComputedStyle(card).backgroundColor), opaque = bgc && bgc[3] >= 0.999;
        for (var e = card; e && e !== office.parentElement; e = e.parentElement) {
          if (e !== office && parseFloat(getComputedStyle(e).opacity) < 0.999) opaque = false;
        }
        if (opaque) score++;
        notes.push("opaque " + name + ": " + (opaque ? "ok" : "no"));
      });
      setTheme(null);
      // (b) and (c): per size, dark theme.
      SIZES.forEach(function (s) {
        size(s[0], s[1]);
        var small = 0, min = 99, what = "";
        texts(card).forEach(function (x) {
          if (x.px < 10.95) small++;
          if (x.px < min) { min = x.px; what = short(x.text); }
        });
        if (!small) score++;
        notes.push("size " + s.join("x") + ": " + (small ? small + " under 11px, " : "ok, ") + "min " + min.toFixed(1) + "px '" + what + "'");
        var ob = office.getBoundingClientRect(), cb = card.getBoundingClientRect(), why = [];
        if (cb.left < ob.left - 1 || cb.right > ob.right + 1 || cb.top < ob.top - 1 || cb.bottom > ob.bottom + 1) why.push("card leaves the window");
        if (card.scrollWidth > card.clientWidth + 1 || card.scrollHeight > card.clientHeight + 1) why.push("card content cut");
        var all = card.querySelectorAll("*");
        for (var i = 0; i < all.length; i++) {
          var el = all[i], cs = getComputedStyle(el);
          if ((cs.overflowX === "auto" || cs.overflowX === "scroll") && el.scrollWidth > el.clientWidth + 1) {
            why.push("sideways scroll in " + (el.id || el.className || el.tagName));
          }
          var r = el.getBoundingClientRect();
          if (r.width && r.height && (r.left < cb.left - 1 || r.right > cb.right + 1)) {
            why.push("outside the card: " + (el.id || (el.getAttribute("class") || "") || el.tagName));
          }
        }
        if (!why.length) score++;
        notes.push("fit " + s.join("x") + ": " + (why.length ? why.slice(0, 3).join("; ") + (why.length > 3 ? " (+" + (why.length - 3) + ")" : "") : "ok"));
      });
      // (e): per agent, at 1280x800, dark theme.
      size(SIZES[0][0], SIZES[0][1]);
      var missing = [];
      payload().agents.forEach(function (a) {
        var g = card.querySelector('.off-agent[data-id="' + a.id + '"]');
        var want = stateWord(a);
        var ok = !!g && texts(g).some(function (x) { return x.px >= 10.95 && want.test(x.text) && !!onScreen(x); });
        if (ok) score++; else missing.push(a.id);
      });
      notes.push("state words: " + (missing.length ? "missing for " + missing.join(",") : "ok"));
    } catch (err) {
      notes.push("threw: " + (err && err.message));
    } finally {
      pe.remove();
      if (oldStyle === null) office.removeAttribute("style"); else office.setAttribute("style", oldStyle);
      setTheme(oldTheme);
    }
    return "score=" + score + " max=19 | " + notes.join(" | ");
  };
})();
