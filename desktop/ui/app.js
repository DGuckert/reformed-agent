const THEME_ORDER = ["system", "light", "dark"];
const THEME_LABELS = {
  system: "Match system",
  light: "Light",
  dark: "Dark",
};
const MOTTO_TRIGGER = "semper";
const SAMPLE_MARKDOWN = [
  "# Reformed Agent Desktop",
  "",
  "Assistant output is **sanitised in Rust** with `strict CSP` and zero inline scripts.",
  "",
  "> Loopback gateway tokens remain in Rust memory.",
  "",
  "- Headings, *emphasis*, `inline code` and lists",
  "- Safe links like [Reformed Agent](https://github.com/yungSNAT/reformed-agent)",
  "- Blocked payloads like [blocked](javascript:alert(1))",
  "",
  "| Surface | Policy |",
  "| --- | --- |",
  "| WebView CSP | connect-src 'none' |",
  "| Gateway | 127.0.0.1 / [::1] / localhost |",
  "",
  "```rust",
  "fn main() {",
  "    println!(\"Reformed Agent Desktop\");",
  "}",
  "```",
].join("\n");

const appState = {
  view: "workspace",
  theme: "system",
  motto: "",
  mottoBuffer: "",
  tauriAvailable: false,
};

function hasTauriIpc() {
  return (
    typeof window !== "undefined" &&
    typeof window.__TAURI_INTERNALS__ === "object" &&
    window.__TAURI_INTERNALS__ !== null &&
    typeof window.__TAURI_INTERNALS__.invoke === "function"
  );
}

async function invokeCommand(command, args = {}) {
  if (!hasTauriIpc()) {
    throw new Error("Tauri IPC is unavailable outside the desktop shell.");
  }
  return window.__TAURI_INTERNALS__.invoke(command, args);
}

function announce(message) {
  const live = document.getElementById("sr-live");
  if (live) {
    live.textContent = message;
  }
}

function setTheme(theme) {
  const normalized = THEME_ORDER.includes(theme) ? theme : "system";
  appState.theme = normalized;
  document.documentElement.setAttribute("data-theme", normalized);
  const btn = document.getElementById("theme-toggle");
  if (btn) {
    btn.textContent = `Colour theme: ${THEME_LABELS[normalized]}`;
  }
}

function switchView(targetView) {
  appState.view = targetView;
  appState.mottoBuffer = "";

  const views = ["workspace", "gateway", "about"];
  for (const name of views) {
    const panel = document.getElementById(`view-${name}`);
    if (panel) {
      panel.hidden = name !== targetView;
    }
  }

  const navButtons = document.querySelectorAll(".nav-btn");
  for (const btn of navButtons) {
    if (btn.dataset.view === targetView) {
      btn.setAttribute("aria-current", "page");
    } else {
      btn.removeAttribute("aria-current");
    }
  }

  const main = document.getElementById("main-content");
  if (main) {
    main.focus();
  }
}

function appendInlineNodes(parent, nodes) {
  for (const node of nodes) {
    switch (node.kind) {
      case "text":
        parent.appendChild(document.createTextNode(node.text));
        break;
      case "strong": {
        const el = document.createElement("strong");
        appendInlineNodes(el, node.children);
        parent.appendChild(el);
        break;
      }
      case "emphasis": {
        const el = document.createElement("em");
        appendInlineNodes(el, node.children);
        parent.appendChild(el);
        break;
      }
      case "code": {
        const el = document.createElement("code");
        el.textContent = node.text;
        parent.appendChild(el);
        break;
      }
      case "link": {
        const el = document.createElement("a");
        el.setAttribute("href", node.href);
        el.setAttribute("rel", "noopener noreferrer");
        el.setAttribute("target", "_blank");
        appendInlineNodes(el, node.children);
        parent.appendChild(el);
        break;
      }
      default:
        break;
    }
  }
}

function renderTableBlock(block) {
  const table = document.createElement("table");
  const thead = document.createElement("thead");
  const headRow = document.createElement("tr");
  for (const cell of block.headers) {
    const th = document.createElement("th");
    th.setAttribute("scope", "col");
    appendInlineNodes(th, cell);
    headRow.appendChild(th);
  }
  thead.appendChild(headRow);
  table.appendChild(thead);

  const tbody = document.createElement("tbody");
  for (const row of block.rows) {
    const tr = document.createElement("tr");
    for (const cell of row) {
      const td = document.createElement("td");
      appendInlineNodes(td, cell);
      tr.appendChild(td);
    }
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  return table;
}

function renderBlock(block) {
  switch (block.kind) {
    case "heading": {
      const level = Math.min(6, Math.max(1, Number(block.level) || 2));
      const el = document.createElement(`h${level}`);
      appendInlineNodes(el, block.children);
      return el;
    }
    case "paragraph": {
      const el = document.createElement("p");
      appendInlineNodes(el, block.children);
      return el;
    }
    case "blockquote": {
      const el = document.createElement("blockquote");
      const p = document.createElement("p");
      appendInlineNodes(p, block.children);
      el.appendChild(p);
      return el;
    }
    case "code_block": {
      const pre = document.createElement("pre");
      const code = document.createElement("code");
      if (block.language) {
        code.setAttribute("data-language", block.language);
      }
      code.textContent = block.code;
      pre.appendChild(code);
      return pre;
    }
    case "list": {
      const list = document.createElement(block.ordered ? "ol" : "ul");
      for (const item of block.items) {
        const li = document.createElement("li");
        appendInlineNodes(li, item);
        list.appendChild(li);
      }
      return list;
    }
    case "table":
      return renderTableBlock(block);
    case "thematic_break":
      return document.createElement("hr");
    default:
      return null;
  }
}

function renderBlocksInto(container, blocks) {
  container.replaceChildren();
  const fragment = document.createDocumentFragment();
  for (const block of blocks) {
    const node = renderBlock(block);
    if (node) {
      fragment.appendChild(node);
    }
  }
  container.appendChild(fragment);
}

async function handleRenderMarkdown() {
  const inputEl = document.getElementById("md-input");
  const errorEl = document.getElementById("md-error");
  const emptyEl = document.getElementById("md-empty");
  const loadingEl = document.getElementById("md-loading");
  const renderedEl = document.getElementById("md-rendered");
  const renderBtn = document.getElementById("md-render-btn");

  const text = inputEl ? inputEl.value : "";
  errorEl.hidden = true;
  errorEl.textContent = "";

  if (!text.trim()) {
    renderedEl.hidden = true;
    renderedEl.replaceChildren();
    emptyEl.hidden = false;
    return;
  }

  emptyEl.hidden = true;
  loadingEl.hidden = false;
  renderBtn.disabled = true;

  try {
    const result = await invokeCommand("render_markdown", { input: text });
    renderBlocksInto(renderedEl, result.blocks || []);
    renderedEl.hidden = false;
    announce("Markdown rendered safely.");
  } catch (err) {
    renderedEl.hidden = true;
    errorEl.textContent = String(err);
    errorEl.hidden = false;
  } finally {
    loadingEl.hidden = true;
    renderBtn.disabled = false;
  }
}

async function handleGatewayValidate(event) {
  event.preventDefault();
  const inputEl = document.getElementById("gateway-url-input");
  const resultEl = document.getElementById("gateway-url-result");
  const url = inputEl ? inputEl.value.trim() : "";

  resultEl.hidden = false;
  resultEl.classList.remove("is-valid", "is-invalid");

  if (!url) {
    resultEl.classList.add("is-invalid");
    resultEl.textContent = "Enter a loopback gateway URL to validate.";
    return;
  }

  try {
    const validated = await invokeCommand("validate_gateway_url", { url });
    resultEl.classList.add("is-valid");
    resultEl.textContent = `Valid loopback endpoint: ${validated.normalized_url} (host ${validated.host}, port ${validated.port}).`;
  } catch (err) {
    resultEl.classList.add("is-invalid");
    resultEl.textContent = `Rejected: ${String(err)}`;
  }
}

function updateGatewayCard(status) {
  const modeEl = document.getElementById("gw-mode");
  const stateEl = document.getElementById("gw-state");
  const protoEl = document.getElementById("gw-protocol");
  const boundaryEl = document.getElementById("gw-boundary");
  const endpointEl = document.getElementById("gw-endpoint");

  if (modeEl) modeEl.textContent = status.mode;
  if (stateEl) stateEl.textContent = status.state;
  if (protoEl) protoEl.textContent = status.protocol;
  if (boundaryEl) {
    boundaryEl.textContent = status.loopback_only ? "Loopback only" : "Unrestricted";
  }
  if (endpointEl) {
    endpointEl.textContent = status.endpoint || "None configured";
  }
}

function updateAboutCard(info) {
  const verEl = document.getElementById("about-version");
  const licEl = document.getElementById("about-license");
  const repoEl = document.getElementById("about-repo");

  if (verEl) verEl.textContent = info.version;
  if (licEl) licEl.textContent = info.license;
  if (repoEl) repoEl.textContent = info.repository;
  appState.motto = info.motto || "";
}

function handleAboutKeydown(event) {
  if (appState.view !== "about") {
    return;
  }
  if (event.key === "Escape") {
    switchView("workspace");
    return;
  }
  if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
    appState.mottoBuffer = (appState.mottoBuffer + event.key.toLowerCase()).slice(
      -MOTTO_TRIGGER.length
    );
    if (appState.mottoBuffer === MOTTO_TRIGGER && appState.motto) {
      const mottoEl = document.getElementById("about-motto");
      if (mottoEl) {
        mottoEl.textContent = appState.motto;
        mottoEl.hidden = false;
      }
    }
  }
}

function wireEvents() {
  const navButtons = document.querySelectorAll(".nav-btn");
  for (const btn of navButtons) {
    btn.addEventListener("click", () => switchView(btn.dataset.view));
  }

  const themeBtn = document.getElementById("theme-toggle");
  if (themeBtn) {
    themeBtn.addEventListener("click", async () => {
      const idx = THEME_ORDER.indexOf(appState.theme);
      const next = THEME_ORDER[(idx + 1) % THEME_ORDER.length];
      setTheme(next);
      if (appState.tauriAvailable) {
        try {
          await invokeCommand("set_theme", { theme: next });
        } catch (err) {
          announce(`Theme update failed: ${String(err)}`);
        }
      }
    });
  }

  const renderBtn = document.getElementById("md-render-btn");
  if (renderBtn) {
    renderBtn.addEventListener("click", () => {
      void handleRenderMarkdown();
    });
  }

  const sampleBtn = document.getElementById("md-sample-btn");
  if (sampleBtn) {
    sampleBtn.addEventListener("click", () => {
      const inputEl = document.getElementById("md-input");
      if (inputEl) {
        inputEl.value = SAMPLE_MARKDOWN;
      }
      void handleRenderMarkdown();
    });
  }

  const clearBtn = document.getElementById("md-clear-btn");
  if (clearBtn) {
    clearBtn.addEventListener("click", () => {
      const inputEl = document.getElementById("md-input");
      if (inputEl) {
        inputEl.value = "";
      }
      void handleRenderMarkdown();
    });
  }

  const gatewayForm = document.getElementById("gateway-form");
  if (gatewayForm) {
    gatewayForm.addEventListener("submit", (event) => {
      void handleGatewayValidate(event);
    });
  }

  const backBtn = document.getElementById("about-back-btn");
  if (backBtn) {
    backBtn.addEventListener("click", () => switchView("workspace"));
  }

  document.addEventListener("keydown", handleAboutKeydown);
}

function signalFirstFrame() {
  if (!appState.tauriAvailable) {
    return;
  }
  window.requestAnimationFrame(() => {
    window.requestAnimationFrame(() => {
      void invokeCommand("first_frame_ready", {}).catch(() => {});
    });
  });
}

async function bootstrap() {
  wireEvents();
  const statusBadge = document.getElementById("header-status");
  const banner = document.getElementById("runtime-banner");

  appState.tauriAvailable = hasTauriIpc();
  if (!appState.tauriAvailable) {
    if (statusBadge) {
      statusBadge.textContent = "Preview mode";
    }
    if (banner) {
      banner.textContent = "Opened outside Tauri; native Rust IPC commands are inactive.";
      banner.hidden = false;
    }
    return;
  }

  try {
    const [info, gwStatus] = await Promise.all([
      invokeCommand("app_info", {}),
      invokeCommand("gateway_status", {}),
    ]);
    setTheme(info.theme);
    updateAboutCard(info);
    updateGatewayCard(gwStatus);
    if (statusBadge) {
      statusBadge.textContent = `Ready v${info.version}`;
      statusBadge.classList.remove("badge-neutral");
      statusBadge.classList.add("badge-ok");
    }
  } catch (err) {
    if (statusBadge) {
      statusBadge.textContent = "IPC error";
      statusBadge.classList.remove("badge-neutral");
      statusBadge.classList.add("badge-error");
    }
    if (banner) {
      banner.textContent = `Failed to load desktop state: ${String(err)}`;
      banner.hidden = false;
    }
  } finally {
    signalFirstFrame();
  }
}

document.addEventListener("DOMContentLoaded", () => {
  void bootstrap();
});
