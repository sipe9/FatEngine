// Editor UI host spike (D-018): layout, docking, popups and viewport input in the web UI; the
// host (fe-ui-spike) composites engine viewports under it and renders them.
//
// To host:   {type:"ready"} · {type:"layout", dpr, viewports:[{id,x,y,w,h}]} (CSS px)
//            {type:"drag", id, dx, dy} · {type:"wheel", id, dy} · {type:"menu", open, rect}
// From host: {type:"stats", fps, frame_ms, latency_ms, resizes}
"use strict";
(function () {
  const host = window.chrome && window.chrome.webview;
  const send = (msg) => { if (host) host.postMessage(msg); };
  const root = document.documentElement;

  // ---------- Docking: panels with movable tabs ----------
  const panels = {
    outliner: { title: "Outliner", body: () => list(["Instance field (10k)", "Camera (perspective)", "Camera (top)", "Sun", "Sky"]) },
    assets: { title: "Assets", body: () => list(["Maps/Boot", "Maps/Instances1k", "Maps/Instances100k", "Engine/Shaders/Scene", "Engine/Fonts/Mono"]) },
    details: { title: "Details", body: () => rows([["Name", "Instance field"], ["Instances", "10,000 per viewport"], ["Seed", "2027"], ["Spacing", "3.0 m"]]) },
    world: { title: "World", body: () => rows([["Gravity", "-9.81 m/s²"], ["Tick rate", "60 Hz"], ["Time of day", "12:00"]]) },
    log: { title: "Log", body: () => list(["Composition host ready", "Viewports: 2 composition swapchains", "WebView2 composition controller attached"]) },
    stats: { title: "Stats", body: () => { const d = document.createElement("div"); d.id = "stats-body"; d.textContent = "No frames yet"; return d; } },
  };
  const docks = { left: ["outliner", "assets"], right: ["details", "world"], bottom: ["log", "stats"] };
  const active = { left: "outliner", right: "details", bottom: "log" };

  function list(items) {
    const ul = document.createElement("ul");
    items.forEach((t) => { const li = document.createElement("li"); li.textContent = t; ul.appendChild(li); });
    return ul;
  }
  function rows(pairs) {
    const d = document.createElement("div");
    pairs.forEach(([k, v]) => {
      const r = document.createElement("div"); r.className = "row";
      const a = document.createElement("span"); a.textContent = k;
      const b = document.createElement("b"); b.textContent = v;
      r.append(a, b); d.appendChild(r);
    });
    return d;
  }

  function renderDock(name) {
    const section = document.querySelector(`[data-dock="${name}"]`);
    const tabs = section.querySelector(".tabs");
    const body = section.querySelector(".panel-body");
    tabs.replaceChildren();
    if (!docks[name].includes(active[name])) active[name] = docks[name][0];
    docks[name].forEach((id) => {
      const t = document.createElement("span");
      t.className = "tab" + (active[name] === id ? " active" : "");
      t.textContent = panels[id].title;
      t.draggable = true;
      t.addEventListener("click", () => { active[name] = id; renderDock(name); });
      t.addEventListener("dragstart", (e) => e.dataTransfer.setData("text/plain", id));
      tabs.appendChild(t);
    });
    body.replaceChildren(active[name] ? panels[active[name]].body() : document.createTextNode(""));
  }
  document.querySelectorAll(".tabs").forEach((tabs) => {
    const target = tabs.closest("[data-dock]").dataset.dock;
    tabs.addEventListener("dragover", (e) => { e.preventDefault(); tabs.classList.add("drop"); });
    tabs.addEventListener("dragleave", () => tabs.classList.remove("drop"));
    tabs.addEventListener("drop", (e) => {
      e.preventDefault();
      tabs.classList.remove("drop");
      const id = e.dataTransfer.getData("text/plain");
      const from = Object.keys(docks).find((d) => docks[d].includes(id));
      if (!from || from === target) return;
      docks[from] = docks[from].filter((x) => x !== id);
      docks[target].push(id);
      active[target] = id;
      renderDock(from); renderDock(target);
    });
  });
  Object.keys(docks).forEach(renderDock);

  // ---------- Splitters ----------
  const sizes = { left: 240, right: 280, bottom: 160, vp0: 0.5 };
  function applySizes() {
    root.style.setProperty("--left", sizes.left + "px");
    root.style.setProperty("--right", sizes.right + "px");
    root.style.setProperty("--bottom", sizes.bottom + "px");
    const vps = document.getElementById("viewports");
    vps.style.setProperty("--vp0", sizes.vp0 + "fr");
    vps.style.setProperty("--vp1", (1 - sizes.vp0) + "fr");
  }
  document.querySelectorAll(".splitter").forEach((sp) => {
    sp.addEventListener("pointerdown", (e) => {
      sp.setPointerCapture(e.pointerId);
      const kind = sp.dataset.split;
      const start = { x: e.clientX, y: e.clientY, ...sizes };
      const vpRect = document.getElementById("viewports").getBoundingClientRect();
      const move = (ev) => {
        const dx = ev.clientX - start.x, dy = ev.clientY - start.y;
        if (kind === "left") sizes.left = Math.max(120, Math.min(600, start.left + dx));
        if (kind === "right") sizes.right = Math.max(120, Math.min(600, start.right - dx));
        if (kind === "bottom") sizes.bottom = Math.max(60, Math.min(500, start.bottom - dy));
        if (kind === "viewports") sizes.vp0 = Math.max(0.15, Math.min(0.85, start.vp0 + dx / vpRect.width));
        applySizes();
      };
      const up = () => { sp.removeEventListener("pointermove", move); sp.removeEventListener("pointerup", up); };
      sp.addEventListener("pointermove", move);
      sp.addEventListener("pointerup", up);
    });
  });
  applySizes();

  // ---------- Viewport rectangles to the host ----------
  let pending = false;
  function reportLayout() {
    pending = false;
    const viewports = [];
    document.querySelectorAll("[data-viewport]").forEach((el) => {
      const r = el.getBoundingClientRect();
      const visible = el.offsetParent !== null && r.width > 0 && r.height > 0;
      viewports.push({ id: Number(el.dataset.viewport), x: r.left, y: r.top, w: visible ? r.width : 0, h: visible ? r.height : 0 });
    });
    send({ type: "layout", dpr: window.devicePixelRatio, viewports });
  }
  const scheduleLayout = () => { if (!pending) { pending = true; requestAnimationFrame(reportLayout); } };
  const ro = new ResizeObserver(scheduleLayout);
  document.querySelectorAll("[data-viewport]").forEach((el) => ro.observe(el));
  window.addEventListener("resize", scheduleLayout);

  // ---------- Viewport input ----------
  document.querySelectorAll("[data-viewport]").forEach((el) => {
    const id = Number(el.dataset.viewport);
    let last = null;
    el.addEventListener("pointerdown", (e) => { el.setPointerCapture(e.pointerId); last = { x: e.clientX, y: e.clientY }; });
    // pointerrawupdate is not aligned to animation frames (pointermove is): lower latency.
    const moveEvent = "onpointerrawupdate" in window ? "pointerrawupdate" : "pointermove";
    el.addEventListener(moveEvent, (e) => {
      if (!last) return;
      send({ type: "drag", id, dx: e.clientX - last.x, dy: e.clientY - last.y });
      last = { x: e.clientX, y: e.clientY };
    });
    el.addEventListener("pointerup", () => { last = null; });
    el.addEventListener("wheel", (e) => { send({ type: "wheel", id, dy: e.deltaY }); e.preventDefault(); }, { passive: false });
  });

  // ---------- The View menu: a popup over viewport 0 ----------
  const button = document.getElementById("view-button");
  const menuList = document.getElementById("view-list");
  function setMenu(open) {
    menuList.hidden = !open;
    button.setAttribute("aria-expanded", String(open));
    const r = menuList.getBoundingClientRect();
    send({ type: "menu", open, rect: open ? { x: r.left, y: r.top, w: r.width, h: r.height } : null });
  }
  button.addEventListener("click", () => setMenu(menuList.hidden));
  menuList.addEventListener("click", (e) => {
    const action = e.target.dataset && e.target.dataset.action;
    const vps = document.getElementById("viewports");
    if (action === "single") vps.classList.add("single");
    if (action === "split") vps.classList.remove("single");
    if (action === "swap") { const a = document.getElementById("vp0"), b = document.getElementById("vp1"); [a.dataset.viewport, b.dataset.viewport] = [b.dataset.viewport, a.dataset.viewport]; scheduleLayout(); }
    if (action === "reset") { Object.assign(sizes, { left: 240, right: 280, bottom: 160, vp0: 0.5 }); vps.classList.remove("single"); applySizes(); }
    if (action) setMenu(false);
  });
  window.feOpenMenu = () => setMenu(true);
  window.feCloseMenu = () => setMenu(false);

  // ---------- Host messages ----------
  if (host) {
    host.addEventListener("message", (e) => {
      const m = e.data;
      if (m && m.type === "stats") {
        const text = `${m.fps.toFixed(0)} fps   frame ${m.frame_ms.toFixed(2)} ms   input latency ${m.latency_ms == null ? "-" : m.latency_ms.toFixed(1) + " ms"}   resizes ${m.resizes}`;
        document.getElementById("status").textContent = text;
        const sb = document.getElementById("stats-body");
        if (sb) sb.textContent = text;
      }
    });
  }
  send({ type: "ready", rawupdate: "onpointerrawupdate" in window });
  scheduleLayout();
})();
