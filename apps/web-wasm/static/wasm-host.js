/*
 * Kanbrix WebAssembly Host Loader (zero npm, zero dependencies).
 *
 * Browsers do not yet expose DOM/fetch syscalls directly to WebAssembly, so this
 * ~130-line vanilla bootstrap instantiates kanbrix_web_wasm.wasm, forwards DOM
 * events and form inputs into Rust linear memory, executes queued /api/v1/* fetch
 * calls, and mounts the XSS-escaped HTML rendered by Rust.
 */
(() => {
  "use strict";

  const encoder = new TextEncoder();
  const decoder = new TextDecoder("utf-8");
  const root = document.getElementById("app");
  let wasm = null;
  let draggedIssueId = null;

  function writeStr(str) {
    const bytes = encoder.encode(str || "");
    const ptr = wasm.kbx_alloc(bytes.length);
    new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
    return [ptr, bytes.length];
  }

  function freeStr(ptr, len) {
    if (ptr && len > 0) wasm.kbx_dealloc(ptr, len);
  }

  function readResult() {
    const ptr = wasm.kbx_result_ptr();
    const len = wasm.kbx_result_len();
    const text = decoder.decode(new Uint8Array(wasm.memory.buffer, ptr, len));
    return JSON.parse(text);
  }

  function syncFormInputs(container) {
    if (!container) return;
    const fields = container.querySelectorAll("input[name], textarea[name], select[name]");
    for (const el of fields) {
      const [np, nl] = writeStr(el.name);
      const [vp, vl] = writeStr(el.value);
      wasm.kbx_set_input(np, nl, vp, vl);
      freeStr(np, nl);
      freeStr(vp, vl);
    }
  }

  async function applyFrame(frame) {
    if (frame.theme) {
      document.documentElement.setAttribute("data-theme", frame.theme);
    }
    if (typeof frame.html === "string") {
      const active = document.activeElement;
      const focusName = active && root.contains(active) ? active.name : null;
      const selStart = focusName && typeof active.selectionStart === "number" ? active.selectionStart : null;
      const selEnd = focusName && typeof active.selectionEnd === "number" ? active.selectionEnd : null;
      root.innerHTML = frame.html;
      if (focusName) {
        const restored = root.querySelector(`[name="${CSS.escape(focusName)}"]`);
        if (restored && typeof restored.focus === "function") {
          restored.focus();
          if (selStart !== null && typeof restored.setSelectionRange === "function") {
            restored.setSelectionRange(selStart, selEnd ?? selStart);
          }
        }
      }
    }
    if (Array.isArray(frame.requests)) {
      for (const req of frame.requests) {
        void dispatchHttp(req);
      }
    }
  }

  async function dispatchHttp(req) {
    try {
      const init = {
        method: req.method || "GET",
        credentials: "include",
        headers: {},
      };
      if (req.body !== null && req.body !== undefined) {
        init.headers["Content-Type"] = "application/json";
        init.body = req.body;
      }
      const res = await fetch(req.url, init);
      const text = await res.text();
      const [ip, il] = writeStr(req.id);
      const [bp, bl] = writeStr(text);
      wasm.kbx_handle_http_response(ip, il, res.status, bp, bl);
      freeStr(ip, il);
      freeStr(bp, bl);
      await applyFrame(readResult());
    } catch (err) {
      const [ip, il] = writeStr(req.id);
      const [bp, bl] = writeStr(JSON.stringify({ error: String(err) }));
      wasm.kbx_handle_http_response(ip, il, 503, bp, bl);
      freeStr(ip, il);
      freeStr(bp, bl);
      await applyFrame(readResult());
    }
  }

  function triggerAction(action, id = "", value = "") {
    const [ap, al] = writeStr(action);
    const [ip, il] = writeStr(id);
    const [vp, vl] = writeStr(value);
    wasm.kbx_handle_action(ap, al, ip, il, vp, vl);
    freeStr(ap, al);
    freeStr(ip, il);
    freeStr(vp, vl);
    void applyFrame(readResult());
  }

  root.addEventListener("submit", (event) => {
    const form = event.target.closest("form[data-action]");
    if (!form || !wasm) return;
    event.preventDefault();
    syncFormInputs(form);
    triggerAction(form.dataset.action, form.dataset.id || "", "");
  });

  root.addEventListener("click", (event) => {
    const btn = event.target.closest("[data-action]");
    if (!btn || btn.tagName === "FORM" || !wasm) return;
    triggerAction(btn.dataset.action, btn.dataset.id || "", btn.dataset.value || "");
  });

  root.addEventListener("change", (event) => {
    const el = event.target.closest("[data-change-action]");
    if (!el || !wasm) return;
    triggerAction(el.dataset.changeAction, el.dataset.id || "", el.value || "");
  });

  root.addEventListener("input", (event) => {
    const el = event.target;
    if (!wasm || !el.name) return;
    const [np, nl] = writeStr(el.name);
    const [vp, vl] = writeStr(el.value);
    wasm.kbx_set_input(np, nl, vp, vl);
    freeStr(np, nl);
    freeStr(vp, vl);
    if (el.dataset.inputAction) {
      triggerAction(el.dataset.inputAction, el.dataset.id || "", el.value || "");
    }
  });

  root.addEventListener("dragstart", (event) => {
    const card = event.target.closest("[data-drag-issue]");
    if (!card) return;
    draggedIssueId = card.dataset.dragIssue;
    event.dataTransfer.effectAllowed = "move";
  });

  root.addEventListener("dragover", (event) => {
    if (event.target.closest("[data-drop-status]")) {
      event.preventDefault();
    }
  });

  root.addEventListener("drop", (event) => {
    const col = event.target.closest("[data-drop-status]");
    if (!col || !draggedIssueId || !wasm) return;
    event.preventDefault();
    const issueId = draggedIssueId;
    draggedIssueId = null;
    triggerAction("move_issue", issueId, col.dataset.dropStatus);
  });

  async function boot() {
    try {
      const url = "/kanbrix_web_wasm.wasm";
      let instance;
      if (WebAssembly.instantiateStreaming) {
        try {
          ({ instance } = await WebAssembly.instantiateStreaming(fetch(url), {}));
        } catch {
          const bytes = await (await fetch(url)).arrayBuffer();
          ({ instance } = await WebAssembly.instantiate(bytes, {}));
        }
      } else {
        const bytes = await (await fetch(url)).arrayBuffer();
        ({ instance } = await WebAssembly.instantiate(bytes, {}));
      }
      wasm = instance.exports;
      wasm.kbx_init();
      await applyFrame(readResult());
    } catch (err) {
      root.textContent = "Failed to load Kanbrix WebAssembly module: " + String(err);
    }
  }

  void boot();
})();
