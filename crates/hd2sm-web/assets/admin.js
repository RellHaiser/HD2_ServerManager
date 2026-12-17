// hd2sm admin site behaviour. Loaded after htmx; the CSP allows no inline script, so everything the
// pages do beyond htmx attributes is here.
//
// - Every non-GET request from the page goes to the JSON API with a JSON body (the "json" extension, set
//   on <body>), and carries the session's CSRF token (hx-headers on <body>).
// - Form fields become JSON like this: number inputs and data-number become numbers (data-scale="60"
//   multiplies: minutes to seconds); checkboxes become true, and with data-bool false when unticked;
//   data-lines textareas become arrays of non-empty lines; data-array fields are always arrays
//   (data-array-name="x" on a container makes "x" an array even when empty); empty fields are left
//   out, or sent as null with data-nullable, or as "" with data-send-empty.
// - JSON answers are never swapped into the page. After a request:
//     data-then="…"   on success, space-separated: reload | go:<url> ({id} is the answer's id) |
//                      refresh:<selector> | reset | login (to the TOTP step or the dashboard) |
//                      link:<selector> (show a set-password link) | effect (show what a profile change
//                      did to the running server, and its warnings) | maplist (what saving a map
//                      list gave)
//     data-done="…"   a message to show on success
//   Messages survive a reload or go that follows them. Failures show the API's error, or go where the
//   error code says (signed out, sudo, TOTP enrolment).
// - data-same-as="name": a "repeat password" field that must match before the request is sent.
// - data-copy="selector": a button that copies that element's text.
// - data-rotation: the map rotation editor.
// - Live pages ([data-live]) listen to the event stream (/admin/api/stream): metric points update the
//   host tiles and the 1-hour charts and refresh the server fragments; server events refresh the event
//   lists; the end of the session goes to the sign-in page. Polling stays as a slow fallback.
// - [data-charts] panels draw a series' history with uPlot for the chosen range.
// - form[data-upload="<url>"] (the Mods page): each chosen file of its input[type=file][data-upload-field]
//   is first sent to that URL as the request body (with a progress bar), the answer's upload id goes into
//   the hidden field of that name, and then htmx sends the form (hx-trigger="uploaded").
// - input[type=file][data-load-into="selector"] (the Map list tab): puts the chosen text file into that
//   textarea, read as Windows-1252 like the game does (UTF-8 when it starts with that mark).
(function () {
  "use strict";

  var FLASH_KEY = "hd2sm-flash";
  var shown = null;

  function flash(text, kind) {
    var box = document.getElementById("flash");
    if (!box) return;
    shown = { text: text, kind: kind || "ok" };
    box.textContent = text;
    box.className = "flash " + shown.kind;
    box.hidden = false;
    clearTimeout(flash.timer);
    if (shown.kind !== "error") {
      flash.timer = setTimeout(function () {
        box.hidden = true;
        shown = null;
      }, shown.kind === "warn" ? 15000 : 6000);
    }
  }

  // Keeps the message on screen across the navigation that follows it.
  function keepFlash() {
    try {
      if (shown) sessionStorage.setItem(FLASH_KEY, JSON.stringify(shown));
    } catch (e) {
      /* storage unavailable: the message is lost */
    }
  }

  document.addEventListener("DOMContentLoaded", function () {
    try {
      var kept = sessionStorage.getItem(FLASH_KEY);
      if (kept) {
        sessionStorage.removeItem(FLASH_KEY);
        kept = JSON.parse(kept);
        flash(kept.text, kept.kind);
      }
    } catch (e) {
      /* nothing kept */
    }
    document.querySelectorAll("[data-rotation]").forEach(filterCatalog);
    document.querySelectorAll("[data-charts]").forEach(function (panel) {
      loadCharts(panel, "1h");
    });
    startStream();
  });

  function root(elt) {
    return elt.closest("form") || elt;
  }

  function fieldOf(form, name) {
    return form.querySelector('[name="' + CSS.escape(name) + '"]');
  }

  function toJson(parameters, elt) {
    var form = root(elt);
    var out = {};
    form.querySelectorAll("[data-array]").forEach(function (input) {
      if (input.name) out[input.name] = [];
    });
    form.querySelectorAll("[data-array-name]").forEach(function (container) {
      out[container.getAttribute("data-array-name")] = [];
    });
    form.querySelectorAll("input[type=checkbox][data-bool]").forEach(function (input) {
      if (input.name) out[input.name] = false;
    });
    parameters.forEach(function (value, name) {
      var input = fieldOf(form, name);
      if (input && input.hasAttribute("data-array")) {
        out[name].push(value);
        return;
      }
      if (input && input.hasAttribute("data-lines")) {
        out[name] = value
          .split(/\r?\n/)
          .map(function (line) { return line.trim(); })
          .filter(function (line) { return line !== ""; });
        return;
      }
      if (value === "") {
        if (input && input.hasAttribute("data-nullable")) out[name] = null;
        if (input && input.hasAttribute("data-send-empty")) out[name] = "";
        return;
      }
      if (input && (input.type === "number" || input.hasAttribute("data-number"))) {
        value = Number(value) * Number(input.getAttribute("data-scale") || 1);
      } else if (input && input.type === "checkbox") {
        value = true;
      }
      out[name] = value;
    });
    return out;
  }

  htmx.defineExtension("json", {
    onEvent: function (name, evt) {
      if (name === "htmx:configRequest" && evt.detail.verb !== "get") {
        evt.detail.headers["Content-Type"] = "application/json";
      }
      return true;
    },
    encodeParameters: function (xhr, parameters, elt) {
      xhr.overrideMimeType("text/json");
      return JSON.stringify(toJson(parameters, elt));
    },
  });

  document.addEventListener("htmx:confirm", function (evt) {
    var form = root(evt.detail.elt);
    var repeat = form.querySelector("[data-same-as]");
    if (!repeat) return;
    var first = fieldOf(form, repeat.getAttribute("data-same-as"));
    if (first && first.value !== repeat.value) {
      evt.preventDefault();
      flash("The two passwords differ.", "error");
    }
  });

  document.addEventListener("htmx:beforeSwap", function (evt) {
    var type = evt.detail.xhr.getResponseHeader("Content-Type") || "";
    if (type.indexOf("application/json") === 0) evt.detail.shouldSwap = false;
  });

  function csrfToken() {
    try {
      return JSON.parse(document.body.getAttribute("hx-headers") || "{}")["X-CSRF-Token"] || "";
    } catch (e) {
      return "";
    }
  }

  document.addEventListener(
    "submit",
    function (evt) {
      var form = evt.target;
      if (!form.matches || !form.matches("form[data-upload]")) return;
      evt.preventDefault();
      var inputs = Array.prototype.filter.call(
        form.querySelectorAll("input[type=file][data-upload-field]"),
        function (input) {
          return input.files && input.files.length;
        }
      );
      var bar = form.querySelector("progress");
      var button = form.querySelector("button:not([type=button])");
      var total = inputs.reduce(function (sum, input) {
        return sum + input.files[0].size;
      }, 0);
      var done = 0;
      form.querySelectorAll("input[type=hidden]").forEach(function (hidden) {
        if (form.querySelector('[data-upload-field="' + hidden.name + '"]')) hidden.value = "";
      });
      function stop() {
        if (bar) bar.hidden = true;
        if (button) button.disabled = false;
      }
      function next(index) {
        if (index >= inputs.length) {
          stop();
          htmx.trigger(form, "uploaded");
          return;
        }
        var input = inputs[index];
        var file = input.files[0];
        var xhr = new XMLHttpRequest();
        xhr.open("POST", form.getAttribute("data-upload"));
        xhr.setRequestHeader("Content-Type", "application/zip");
        xhr.setRequestHeader("X-CSRF-Token", csrfToken());
        xhr.upload.onprogress = function (e) {
          if (bar) bar.value = done + e.loaded;
        };
        xhr.onload = function () {
          var body = parse(xhr);
          if (xhr.status >= 200 && xhr.status < 300 && body && body.upload) {
            var field = form.querySelector(
              'input[type=hidden][name="' + CSS.escape(input.getAttribute("data-upload-field")) + '"]'
            );
            if (field) field.value = body.upload;
            done += file.size;
            next(index + 1);
          } else {
            stop();
            failed(xhr.status, body);
          }
        };
        xhr.onerror = function () {
          stop();
          flash("The upload failed: hd2sm did not answer.", "error");
        };
        xhr.send(file);
      }
      if (bar) {
        bar.max = total || 1;
        bar.value = 0;
        bar.hidden = false;
      }
      if (button) button.disabled = true;
      next(0);
    },
    true
  );

  function parse(xhr) {
    try {
      return JSON.parse(xhr.responseText);
    } catch (e) {
      return null;
    }
  }

  // What saving a server's map list gave (the Map list tab).
  function mapListSaved(body) {
    if (!body) return;
    var warnings = body.warnings || [];
    var text = body.own
      ? "Saved: " + body.maps + (body.maps === 1 ? " map" : " maps") + ". Restart the server to use it."
      : "That is the list the server has without one of its own, so it uses that one.";
    flash([text].concat(warnings).join("\n"), warnings.length ? "warn" : "ok");
  }

  // What a profile save or activation did, and its warnings.
  function effect(body) {
    if (!body) return;
    var lines = [];
    if (body.effect && body.effect.note) lines.push(body.effect.note);
    (body.issues || []).forEach(function (issue) {
      lines.push("Warning, " + issue.field + ": " + issue.message);
    });
    if (lines.length) flash(lines.join("\n"), body.issues && body.issues.length ? "warn" : "ok");
  }

  function then(actions, body, elt) {
    actions.split(/\s+/).forEach(function (action) {
      if (!action) return;
      var colon = action.indexOf(":");
      var what = colon < 0 ? action : action.slice(0, colon);
      var arg = colon < 0 ? "" : action.slice(colon + 1);
      switch (what) {
        case "reload":
          keepFlash();
          location.reload();
          break;
        case "go":
          keepFlash();
          location.assign(arg.replace("{id}", body && body.id != null ? body.id : ""));
          break;
        case "login":
          location.assign(body && body.stage === "awaiting_totp" ? "/admin/login/totp" : "/admin/");
          break;
        case "refresh":
          document.querySelectorAll(arg).forEach(function (target) {
            htmx.trigger(target, "refresh");
          });
          break;
        case "reset":
          if (root(elt).reset) root(elt).reset();
          break;
        case "effect":
          effect(body);
          break;
        case "maplist":
          mapListSaved(body);
          break;
        case "link":
          var box = document.querySelector(arg);
          if (box && body && body.set_password_link) {
            box.querySelector("output").textContent = location.origin + body.set_password_link;
            box.hidden = false;
          }
          break;
      }
    });
  }

  function failed(status, body) {
    var code = body && body.code;
    switch (code) {
      case "signed_out":
      case "totp_pending":
        location.assign("/admin/login");
        return;
      case "csrf":
      case "sudo_required":
        location.reload();
        return;
      case "totp_enrolment_required":
        location.assign("/admin/account/totp");
        return;
      case "password_change_required":
        location.assign("/admin/account");
        return;
    }
    flash((body && body.error) || "The request failed (" + status + ").", "error");
  }

  document.addEventListener("htmx:afterRequest", function (evt) {
    var xhr = evt.detail.xhr;
    var elt = evt.detail.elt;
    if (!xhr || !elt) return;
    if (!xhr.status) {
      flash("hd2sm did not answer.", "error");
      return;
    }
    var body = parse(xhr);
    if (!evt.detail.successful) {
      failed(xhr.status, body);
      return;
    }
    var done = elt.closest("[data-done]");
    if (done) flash(done.getAttribute("data-done"), "ok");
    var next = elt.closest("[data-then]");
    if (next) then(next.getAttribute("data-then"), body, elt);
  });

  document.addEventListener("click", function (evt) {
    var button = evt.target.closest("[data-copy]");
    if (!button) return;
    var source = document.querySelector(button.getAttribute("data-copy"));
    if (source && navigator.clipboard) {
      navigator.clipboard.writeText(source.textContent.trim()).then(function () {
        flash("Copied.", "ok");
      });
    }
  });

  document.addEventListener("change", function (evt) {
    var input = evt.target;
    if (!input.matches || !input.matches("input[type=file][data-load-into]")) return;
    var area = document.querySelector(input.getAttribute("data-load-into"));
    var file = input.files && input.files[0];
    if (!area || !file) return;
    if (file.size > 1024 * 1024) {
      flash("That file is larger than the 1 MB the game reads.", "error");
      input.value = "";
      return;
    }
    file.arrayBuffer().then(
      function (buffer) {
        var head = new Uint8Array(buffer, 0, Math.min(3, buffer.byteLength));
        var utf8 = head[0] === 0xef && head[1] === 0xbb && head[2] === 0xbf;
        area.value = new TextDecoder(utf8 ? "utf-8" : "windows-1252").decode(buffer);
        input.value = "";
        flash("Loaded " + file.name + " into the editor. Save to use it.", "ok");
      },
      function () {
        flash("That file could not be read.", "error");
      }
    );
  });

  // Map rotation editor. The rotation is a list of <li> holding a hidden data-array input named
  // "rotation"; buttons with data-rot move, remove and add entries. The catalogue lists the maps of every
  // style (data-style); only those of the style chosen in the form's [data-style-select] are shown.

  function rotationList(editor) {
    return editor.querySelector("ol.rotation");
  }

  function addMap(editor, name) {
    name = name.trim();
    if (!name) return;
    var template = editor.querySelector("template[data-rot-item]");
    var item = template.content.firstElementChild.cloneNode(true);
    item.querySelector("input").value = name;
    item.querySelector(".map").textContent = name;
    rotationList(editor).appendChild(item);
  }

  function currentStyle(editor) {
    var form = editor.closest("form");
    var select = form && form.querySelector("[data-style-select]");
    return select ? select.value : "";
  }

  function visibleCatalog(editor) {
    return Array.prototype.filter.call(
      editor.querySelectorAll("[data-rot=add][data-map]"),
      function (button) { return !button.closest("li").hidden; }
    );
  }

  function filterCatalog(editor) {
    var style = currentStyle(editor);
    var shownCount = 0;
    editor.querySelectorAll("ul.catalog li[data-style]").forEach(function (item) {
      item.hidden = item.getAttribute("data-style") !== style;
      if (!item.hidden) shownCount += 1;
    });
    var none = editor.querySelector("[data-catalog-empty]");
    if (none) none.hidden = shownCount > 0;
  }

  function shuffle(items) {
    for (var i = items.length - 1; i > 0; i -= 1) {
      var j = Math.floor(Math.random() * (i + 1));
      var swap = items[i];
      items[i] = items[j];
      items[j] = swap;
    }
    return items;
  }

  document.addEventListener("click", function (evt) {
    var button = evt.target.closest("[data-rot]");
    if (!button) return;
    var editor = button.closest("[data-rotation]");
    if (!editor) return;
    evt.preventDefault();
    var list = rotationList(editor);
    var item = button.closest("ol.rotation > li");
    var items = Array.prototype.slice.call(list.children);
    switch (button.getAttribute("data-rot")) {
      case "up":
        if (item && item.previousElementSibling) list.insertBefore(item, item.previousElementSibling);
        break;
      case "down":
        if (item && item.nextElementSibling) list.insertBefore(item.nextElementSibling, item);
        break;
      case "remove":
        if (item) item.remove();
        break;
      case "add":
        addMap(editor, button.getAttribute("data-map"));
        break;
      case "add-typed":
        var input = editor.querySelector("[data-rot-name]");
        addMap(editor, input.value);
        input.value = "";
        break;
      case "shuffle":
        shuffle(items).forEach(function (child) { list.appendChild(child); });
        break;
      case "sort":
        items
          .sort(function (a, b) {
            return a.querySelector("input").value.localeCompare(b.querySelector("input").value);
          })
          .forEach(function (child) { list.appendChild(child); });
        break;
      case "random":
        // Maps of this style not in the rotation yet, in random order.
        var count = Number(editor.querySelector("[data-rot-count]").value) || 1;
        var taken = items.map(function (child) { return child.querySelector("input").value; });
        var pool = shuffle(visibleCatalog(editor).filter(function (choice) {
          return taken.indexOf(choice.getAttribute("data-map")) < 0;
        }));
        if (!pool.length) flash("Every map of this style is in the rotation already.", "ok");
        pool.slice(0, count).forEach(function (choice) {
          addMap(editor, choice.getAttribute("data-map"));
        });
        break;
      case "clear":
        list.textContent = "";
        break;
    }
  });

  document.addEventListener("keydown", function (evt) {
    if (evt.key === "Enter" && evt.target.matches("[data-rot-name]")) {
      evt.preventDefault();
      var editor = evt.target.closest("[data-rotation]");
      addMap(editor, evt.target.value);
      evt.target.value = "";
    }
  });

  document.addEventListener("change", function (evt) {
    if (!evt.target.matches("[data-style-select]")) return;
    var form = evt.target.closest("form");
    if (form) form.querySelectorAll("[data-rotation]").forEach(filterCatalog);
  });

  // Charts. Each panel ([data-charts="server" | "host"]) loads `data-chart-url?range=…` (columns: times,
  // then one array per value) and draws one small uPlot chart per group of values.

  var CHARTS = {
    server: [
      { title: "Players", lines: [["players", "players"], ["max_players", "slots"]] },
      { title: "CPU (% of one core)", lines: [["cpu", "CPU"]] },
      { title: "Memory (MiB)", lines: [["memory_mb", "working set"]] },
      { title: "Status query (ms)", lines: [["rtt_ms", "reply time"]] },
    ],
    host: [
      { title: "CPU (%)", lines: [["cpu", "machine"], ["hd2sm_cpu", "hd2sm, one core"]] },
      { title: "Memory (MiB)", lines: [["memory_used_mb", "used"], ["memory_total_mb", "total"]] },
      { title: "Network (KiB/s)", lines: [["net_rx_kbps", "in"], ["net_tx_kbps", "out"]] },
      { title: "Free disk (GiB)", lines: [["disk_free_gb", "data volume"]] },
    ],
  };
  var COLORS = ["#3b82f6", "#f97316", "#22c55e", "#a855f7"];
  var CHART_HEIGHT = 170;

  function cssVar(name, fallback) {
    var value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    return value || fallback;
  }

  function emptyColumn(times) {
    return times.map(function () { return null; });
  }

  function buildCharts(panel, data) {
    var grid = panel.querySelector(".chart-grid");
    grid.textContent = "";
    var empty = panel.querySelector(".chart-empty");
    if (empty) empty.hidden = data.times.length > 0;
    var text = cssVar("--muted", "#888");
    var line = cssVar("--line", "#ddd");
    var specs = CHARTS[panel.getAttribute("data-charts")] || [];
    // Every box goes into the grid before any is measured: a lone first box would take the whole row
    // (auto-fit), its chart would be drawn that wide and then overlap the boxes added after it.
    var boxes = specs.map(function () {
      var box = document.createElement("div");
      box.className = "chart";
      grid.appendChild(box);
      return box;
    });
    panel.hd2smCharts = specs.map(function (spec, index) {
      var box = boxes[index];
      var columns = [data.times.slice()].concat(
        spec.lines.map(function (entry) {
          return (data.values[entry[0]] || emptyColumn(data.times)).slice();
        })
      );
      var options = {
        title: spec.title,
        width: Math.max(box.clientWidth, 240),
        height: CHART_HEIGHT,
        series: [{}].concat(
          spec.lines.map(function (entry, i) {
            return { label: entry[1], stroke: COLORS[i % COLORS.length], width: 1.5, points: { show: false } };
          })
        ),
        axes: [
          { stroke: text, grid: { stroke: line, width: 1 }, ticks: { stroke: line } },
          { stroke: text, grid: { stroke: line, width: 1 }, ticks: { stroke: line }, size: 50 },
        ],
      };
      return { spec: spec, box: box, columns: columns, plot: new uPlot(options, columns, box) };
    });
  }

  function loadCharts(panel, range) {
    if (typeof uPlot === "undefined") return;
    panel.hd2smRange = range;
    panel.querySelectorAll("[data-chart-range]").forEach(function (button) {
      button.setAttribute("aria-pressed", String(button.getAttribute("data-chart-range") === range));
    });
    fetch(panel.getAttribute("data-chart-url") + "?range=" + encodeURIComponent(range), {
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    })
      .then(function (response) {
        if (!response.ok) throw new Error("HTTP " + response.status);
        return response.json();
      })
      .then(function (data) { buildCharts(panel, data); })
      .catch(function (error) { flash("The history could not be loaded (" + error.message + ").", "error"); });
  }

  // A live point, on the 1-hour range.
  function appendPoint(panel, at, values) {
    if (panel.hd2smRange !== "1h" || !panel.hd2smCharts) return;
    var horizon = at - 3600;
    panel.hd2smCharts.forEach(function (chart) {
      var columns = chart.columns;
      columns[0].push(at);
      chart.spec.lines.forEach(function (entry, i) {
        var value = values[entry[0]];
        columns[i + 1].push(value == null ? null : value);
      });
      while (columns[0].length && columns[0][0] < horizon) {
        columns.forEach(function (column) { column.shift(); });
      }
      chart.plot.setData(columns);
    });
    var empty = panel.querySelector(".chart-empty");
    if (empty) empty.hidden = true;
  }

  document.addEventListener("click", function (evt) {
    var button = evt.target.closest("[data-chart-range]");
    if (!button) return;
    loadCharts(button.closest("[data-charts]"), button.getAttribute("data-chart-range"));
  });

  var resizeTimer = null;
  window.addEventListener("resize", function () {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(function () {
      document.querySelectorAll("[data-charts]").forEach(function (panel) {
        (panel.hd2smCharts || []).forEach(function (chart) {
          chart.plot.setSize({ width: Math.max(chart.box.clientWidth, 240), height: CHART_HEIGHT });
        });
      });
    }, 200);
  });

  // Host tiles.
  function fixed(value, digits) {
    return value == null ? "–" : value.toFixed(digits);
  }

  function updateTiles(host) {
    var tiles = {
      cpu: host.cpu == null ? "–" : fixed(host.cpu, 0) + " %",
      memory: host.memory_used_mb == null ? "–"
        : fixed(host.memory_used_mb / 1024, 1) + " / " + fixed(host.memory_total_mb / 1024, 1) + " GiB",
      disk: host.disk_free_gb == null ? "–" : fixed(host.disk_free_gb, 0) + " GiB",
      network: host.net_rx_kbps == null ? "–"
        : "↓ " + fixed(host.net_rx_kbps, 0) + " ↑ " + fixed(host.net_tx_kbps, 0) + " KiB/s",
    };
    Object.keys(tiles).forEach(function (name) {
      var tile = document.querySelector('[data-tile="' + name + '"]');
      if (tile) tile.textContent = tiles[name];
    });
  }

  // The event stream.
  function refresh(selector) {
    var target = document.querySelector(selector);
    if (target) htmx.trigger(target, "refresh");
  }

  function startStream() {
    if (!document.querySelector("[data-live]") || !window.EventSource) return;
    var source = new EventSource("/admin/api/stream");
    source.addEventListener("metrics", function (evt) {
      var data = JSON.parse(evt.data);
      document.querySelectorAll("[data-charts]").forEach(function (panel) {
        var values = data.series[panel.getAttribute("data-chart-series")];
        if (values) appendPoint(panel, data.at, values);
      });
      if (data.series.host) updateTiles(data.series.host);
      refresh("#servers");
      refresh("#live");
    });
    source.addEventListener("event", function () {
      refresh("#events");
      refresh("#live");
      refresh("#servers");
    });
    source.addEventListener("signed_out", function () {
      source.close();
      location.assign("/admin/login");
    });
  }
})();
