(function () {
  "use strict";
  var data = JSON.parse(document.getElementById("bongos-data").textContent);
  var stage = document.getElementById("bd-stage");
  var svg = stage.querySelector("svg");
  var panel = document.getElementById("bd-panel");
  var titleEl = document.getElementById("bd-title");
  var bodyEl = document.getElementById("bd-content");
  var scale = 1, tx = 0, ty = 0;
  var selected = null;

  function apply() {
    if (svg) {
      svg.style.transform = "translate(" + tx + "px," + ty + "px) scale(" + scale + ")";
    }
  }

  function size() {
    var box = svg && svg.viewBox && svg.viewBox.baseVal;
    var w = box && box.width ? box.width : svg ? svg.getBoundingClientRect().width / scale : 0;
    var h = box && box.height ? box.height : svg ? svg.getBoundingClientRect().height / scale : 0;
    return { w: w || 1, h: h || 1 };
  }

  function fit() {
    if (!svg) return;
    var s = size();
    svg.style.width = s.w + "px";
    svg.style.height = s.h + "px";
    var cw = stage.clientWidth, ch = stage.clientHeight;
    scale = Math.min(cw / s.w, ch / s.h, 1) || 1;
    tx = (cw - s.w * scale) / 2;
    ty = (ch - s.h * scale) / 2;
    apply();
  }

  function zoomAt(factor, x, y) {
    var next = Math.max(0.05, Math.min(20, scale * factor));
    var k = next / scale;
    tx = x - (x - tx) * k;
    ty = y - (y - ty) * k;
    scale = next;
    apply();
  }

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function findBox(id) {
    for (var i = 0; i < data.boxes.length; i++) {
      if (data.boxes[i].id === id) return data.boxes[i];
    }
    return null;
  }

  function safeHref(u) {
    return !/^\s*(javascript|data|vbscript):/i.test(u);
  }

  function addNotes(parent, id) {
    data.notes.forEach(function (note) {
      if (note.box_id !== id) return;
      note.sections.forEach(function (sec) {
        var s = el("div", "bd-section" + (sec.agent ? " agent-section" : ""));
        var h = el("h3", "", sec.heading);
        if (sec.agent) h.appendChild(el("span", "agent-badge", "agent"));
        s.appendChild(h);
        s.appendChild(el("div", "bd-body", sec.body));
        parent.appendChild(s);
      });
    });
  }

  function open(rect) {
    var id = rect.getAttribute("data-id");
    var box = findBox(id);
    if (!box) return;
    if (selected) selected.classList.remove("selected");
    selected = rect;
    rect.classList.add("selected");
    titleEl.textContent = box.label || box.id;
    bodyEl.textContent = "";
    if (box.binding) {
      var b = box.binding;
      var line = b.path + ":" + b.start_line + (b.end_line !== b.start_line ? "-" + b.end_line : "");
      var holder = el("div", "bd-binding");
      if (b.url && safeHref(b.url)) {
        var a = el("a", "", line);
        a.setAttribute("href", b.url);
        a.setAttribute("rel", "noopener noreferrer");
        holder.appendChild(a);
      } else {
        holder.textContent = line;
      }
      bodyEl.appendChild(holder);
    }
    if (box.text) bodyEl.appendChild(el("div", "bd-text", box.text));
    addNotes(bodyEl, id);
    panel.hidden = false;
  }

  function close() {
    panel.hidden = true;
    if (selected) selected.classList.remove("selected");
    selected = null;
  }

  var rects = svg ? svg.querySelectorAll("rect.box[data-id]") : [];
  Array.prototype.forEach.call(rects, function (r) {
    r.setAttribute("tabindex", "0");
    r.addEventListener("click", function () { if (!moved) open(r); });
    r.addEventListener("keydown", function (e) {
      if (e.key === "Enter") { open(r); e.stopPropagation(); }
    });
  });
  document.getElementById("bd-close").addEventListener("click", close);

  var drag = null, moved = false;
  stage.addEventListener("pointerdown", function (e) {
    drag = { x: e.clientX, y: e.clientY };
    moved = false;
  });
  window.addEventListener("pointermove", function (e) {
    if (!drag) return;
    var dx = e.clientX - drag.x, dy = e.clientY - drag.y;
    if (!moved && Math.abs(dx) + Math.abs(dy) < 4) return;
    moved = true;
    stage.classList.add("dragging");
    tx += dx;
    ty += dy;
    drag = { x: e.clientX, y: e.clientY };
    apply();
  });
  window.addEventListener("pointerup", function () {
    drag = null;
    stage.classList.remove("dragging");
  });
  stage.addEventListener("wheel", function (e) {
    e.preventDefault();
    var r = stage.getBoundingClientRect();
    zoomAt(e.deltaY < 0 ? 1.1 : 1 / 1.1, e.clientX - r.left, e.clientY - r.top);
  }, { passive: false });

  window.addEventListener("keydown", function (e) {
    var step = 40;
    var cx = stage.clientWidth / 2, cy = stage.clientHeight / 2;
    switch (e.key) {
      case "Escape": close(); break;
      case "ArrowLeft": tx += step; apply(); break;
      case "ArrowRight": tx -= step; apply(); break;
      case "ArrowUp": ty += step; apply(); break;
      case "ArrowDown": ty -= step; apply(); break;
      case "+": case "=": zoomAt(1.2, cx, cy); break;
      case "-": case "_": zoomAt(1 / 1.2, cx, cy); break;
      case "0": fit(); break;
      default: return;
    }
    e.preventDefault();
  });
  window.addEventListener("resize", fit);
  document.title = data.title || document.title;
  fit();
})();
