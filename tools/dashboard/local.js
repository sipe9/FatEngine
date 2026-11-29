// A local stand-in for the published dashboard's runtime (`dash`), so `fe dashboard` can build an
// offline copy of tools/dashboard/page.html: it serves the exported data embedded in the page,
// runs `dash.calc` formulas and `dash.draw` drawings, and redraws on resize. Only what the page
// uses is implemented.
(function () {
  "use strict";
  var datasets = window.FE_LOCAL_DATA || {};
  var calcs = {};
  var draws = [];
  var cache = {};

  function ok(rows) { return { status: "ok", data: rows, columns: rows.length ? Object.keys(rows[0]) : [], refreshing: false, truncated: false }; }
  function missing() { return { status: "missing", data: [], message: "not exported", refreshing: false, truncated: false }; }

  function data(id) {
    if (cache[id]) return cache[id];
    var result;
    if (Object.prototype.hasOwnProperty.call(datasets, id)) {
      result = ok(datasets[id].rows || []);
    } else if (calcs[id]) {
      var inputs = calcs[id].inputs.map(function (input) { return data(input); });
      if (inputs.some(function (d) { return d.status !== "ok"; })) {
        result = missing();
      } else {
        try {
          var value = calcs[id].fn.apply(null, inputs.map(function (d) { return d.data; }));
          result = Array.isArray(value) ? ok(value) : { status: "ok", data: value, refreshing: false, truncated: false };
        } catch (e) {
          result = { status: "error", data: null, message: String(e), refreshing: false, truncated: false };
          console.error("calc " + id, e);
        }
      }
    } else {
      result = missing();
    }
    cache[id] = result;
    return result;
  }

  function runDraws() {
    draws.forEach(function (d) {
      document.querySelectorAll('[data-draw="' + d.name + '"]').forEach(function (el) {
        try { d.fn(el); } catch (e) { console.error("draw " + d.name, e); }
      });
    });
  }

  window.dash = {
    data: data,
    calc: function (id, spec) { calcs[id] = spec; },
    loader: function () {},
    draw: function (name, fn) { if (typeof fn === "function") draws.push({ name: name, fn: fn }); else runDraws(); },
    onData: function (fn) { fn(); },
    params: function () { return {}; },
    setParams: function () {},
    resetParams: function () {},
    setLink: function () {},
    refresh: function () {},
    colors: ["var(--fe-series-1)", "var(--fe-series-2)", "var(--fe-series-3)", "var(--fe-series-4)"],
  };

  // Drawings run once every script has declared them, and again when the width changes.
  window.addEventListener("load", function () {
    document.querySelectorAll(".dash-skeleton").forEach(function (el) { el.classList.remove("dash-skeleton"); });
    runDraws();
    var width = window.innerWidth;
    var timer = null;
    window.addEventListener("resize", function () {
      if (window.innerWidth === width) return;
      width = window.innerWidth;
      clearTimeout(timer);
      timer = setTimeout(runDraws, 100);
    });
  });
})();
