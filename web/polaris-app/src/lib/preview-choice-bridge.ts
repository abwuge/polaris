/**
 * Selection bridge between sandboxed autonomous preview iframes (`srcdoc`) and
 * `AutonomousModal.svelte`.
 *
 * Supports two complementary layers:
 * 1. Explicit API (`window.polarisPreview.select(choice, detail)` or
 *    `window.parent.postMessage({ type: "polaris:preview-select", choice, detail }, "*")`
 *    or `data-polaris-choice="..."` attributes).
 * 2. Automatic DOM heuristics for standard radio buttons, selects, checkboxes,
 *    and clickable option cards/tabs that toggle `.active`/`.selected` or ARIA
 *    selection attributes without Polaris-specific JavaScript.
 */

export interface PreviewSelection {
  choice: string;
  detail?: string;
  source: "iframe" | "iframe_initial" | "chip";
}

export type PreviewBridgeEvent =
  | { kind: "select"; selection: PreviewSelection }
  | { kind: "clear" };

const MAX_CHOICE_LEN = 240;
const MAX_DETAIL_LEN = 400;

function normalizeText(raw: unknown, maxLen: number): string {
  if (typeof raw !== "string") return "";
  const compact = raw.replace(/\s+/g, " ").trim();
  if (!compact) return "";
  return compact.length > maxLen ? `${compact.slice(0, maxLen - 1)}…` : compact;
}

export function parsePreviewBridgeMessage(
  data: unknown,
  expectedToken?: string,
): PreviewBridgeEvent | null {
  if (!data || typeof data !== "object") return null;
  const record = data as Record<string, unknown>;
  const type = typeof record.type === "string" ? record.type : "";
  if (
    type !== "polaris:preview-select" &&
    type !== "polaris:select" &&
    type !== "polaris:preview-clear" &&
    type !== "polaris:clear"
  ) {
    return null;
  }

  if (
    expectedToken &&
    typeof record.token === "string" &&
    record.token !== expectedToken
  ) {
    return null;
  }

  if (type === "polaris:preview-clear" || type === "polaris:clear") {
    return { kind: "clear" };
  }

  const choice = normalizeText(
    record.choice ?? record.label ?? record.value ?? record.option,
    MAX_CHOICE_LEN,
  );
  if (!choice) return null;

  const rawDetail = normalizeText(
    record.detail ?? record.summary ?? record.description,
    MAX_DETAIL_LEN,
  );
  const detail = rawDetail && rawDetail !== choice ? rawDetail : undefined;
  const source: PreviewSelection["source"] =
    record.source === "initial" ? "iframe_initial" : "iframe";

  return {
    kind: "select",
    selection: {
      choice,
      ...(detail ? { detail } : {}),
      source,
    },
  };
}

export function matchQuickReply(
  choice: string,
  quickReplies: readonly string[],
): string | null {
  const target = normalizeText(choice, MAX_CHOICE_LEN).toLowerCase();
  if (!target || quickReplies.length === 0) return null;

  for (const reply of quickReplies) {
    if (normalizeText(reply, MAX_CHOICE_LEN).toLowerCase() === target) {
      return reply;
    }
  }

  // Unique prefix match (e.g. iframe emits "方案 B" and quick reply is "方案 B：全量自愈").
  const prefixMatches = quickReplies.filter((reply) => {
    const norm = normalizeText(reply, MAX_CHOICE_LEN).toLowerCase();
    if (!norm.startsWith(target)) return false;
    const next = norm.charAt(target.length);
    return !next || /[\s:：\-—–(（·、]/.test(next);
  });
  if (prefixMatches.length === 1) return prefixMatches[0];

  // Reverse prefix match (e.g. iframe emits "方案 B：全量自愈" and quick reply is "方案 B").
  const reverseMatches = quickReplies.filter((reply) => {
    const norm = normalizeText(reply, MAX_CHOICE_LEN).toLowerCase();
    if (!norm || !target.startsWith(norm)) return false;
    const next = target.charAt(norm.length);
    return !next || /[\s:：\-—–(（·、]/.test(next);
  });
  if (reverseMatches.length === 1) return reverseMatches[0];

  return null;
}

export function composeAutonomousSubmission(params: {
  choice?: string | null;
  detail?: string | null;
  note?: string | null;
}): string | undefined {
  const choice = normalizeText(params.choice ?? "", MAX_CHOICE_LEN);
  const rawDetail = normalizeText(params.detail ?? "", MAX_DETAIL_LEN);
  const detail =
    rawDetail && choice && !choice.includes(rawDetail) && rawDetail !== choice
      ? rawDetail
      : "";
  const note = (params.note ?? "").trim();

  if (!choice && !note) return undefined;
  if (!choice) return note;

  const choiceLine = detail ? `${choice} — ${detail}` : choice;
  if (!note) return choiceLine;
  return `${choiceLine}\n${note}`;
}

function buildBridgeScript(token: string): string {
  const tokenJson = JSON.stringify(token);
  return `<script data-polaris-preview-bridge>
(function () {
  if (window.__polarisPreviewBridgeInstalled) return;
  window.__polarisPreviewBridgeInstalled = true;

  var TOKEN = ${tokenJson};
  var explicitSelection = false;
  var lastPostedKey = "";

  var CHOICE_ATTRS = [
    "data-polaris-choice",
    "data-choice",
    "data-option",
    "data-plan",
    "data-variant",
    "data-selection"
  ];
  var DETAIL_ATTRS = [
    "data-polaris-detail",
    "data-detail",
    "data-summary"
  ];
  var HEADING_SELECTOR =
    "h1,h2,h3,h4,.title,.name,.card-title,.plan-title,.option-title,.heading,strong,b";
  var DESC_SELECTOR =
    "p,.desc,.description,.summary,.subtitle,.card-desc,.option-desc";
  var ACTIVE_CLASS_RE = /^(active|selected|is-active|is-selected|chosen|current|checked)$/i;

  function clean(text, maxLen) {
    if (typeof text !== "string") return "";
    var s = text.replace(/\\s+/g, " ").trim();
    if (!s) return "";
    return s.length > maxLen ? s.slice(0, maxLen - 1) + "…" : s;
  }

  function postSelect(choice, detail, source) {
    var c = clean(choice, ${MAX_CHOICE_LEN});
    if (!c) return;
    var d = clean(detail || "", ${MAX_DETAIL_LEN});
    if (d === c) d = "";
    var src = source || "user";
    var key = src + "|" + c + "|" + d;
    if (src === "initial" && key === lastPostedKey) return;
    lastPostedKey = key;
    try {
      window.parent.postMessage(
        {
          type: "polaris:preview-select",
          token: TOKEN,
          choice: c,
          detail: d || undefined,
          source: src
        },
        "*"
      );
    } catch (_) {}
  }

  function postClear() {
    lastPostedKey = "";
    try {
      window.parent.postMessage({ type: "polaris:preview-clear", token: TOKEN }, "*");
    } catch (_) {}
  }

  // Explicit choices take precedence over DOM inference for this interaction only.
  function beginInteraction() {
    explicitSelection = false;
  }
  window.addEventListener("click", beginInteraction, true);
  window.addEventListener("keydown", beginInteraction, true);

  function select(choice, detail) {
    // Preview scripts also pass internal state objects. Only forward display text.
    if (typeof choice !== "string" || !choice.trim()) return;
    explicitSelection = true;
    postSelect(choice, detail, "user");
  }

  try {
    Object.defineProperty(window, "polarisPreview", {
      value: Object.freeze({
        select: select,
        confirm: select,
        clear: function () {
          explicitSelection = true;
          postClear();
        }
      }),
      configurable: true
    });
  } catch (_) {}

  function getAttr(el, names) {
    if (!el || !el.getAttribute) return "";
    for (var i = 0; i < names.length; i++) {
      var v = el.getAttribute(names[i]);
      if (v && v.trim()) return v.trim();
    }
    return "";
  }

  function isOpaqueCode(value) {
    return value.length <= 16 && /^[a-z0-9_-]+$/i.test(value);
  }

  function firstLine(text) {
    if (!text) return "";
    var lines = String(text).split(/\\r?\\n/);
    for (var i = 0; i < lines.length; i++) {
      var t = lines[i].replace(/\\s+/g, " ").trim();
      if (t) return t;
    }
    return "";
  }

  function extractHeading(el) {
    if (!el || !el.querySelector) return "";
    var h = el.querySelector(HEADING_SELECTOR);
    if (h) {
      var t = clean(h.innerText || h.textContent || "", 160);
      if (t) return t;
    }
    return "";
  }

  function extractDetail(el, choice) {
    var attr = clean(getAttr(el, DETAIL_ATTRS), ${MAX_DETAIL_LEN});
    if (attr && attr !== choice) return attr;
    if (!el || !el.querySelector) return "";
    var d = el.querySelector(DESC_SELECTOR);
    if (d) {
      var t = clean(d.innerText || d.textContent || "", 240);
      if (t && t !== choice && (!choice || choice.indexOf(t) === -1)) return t;
    }
    return "";
  }

  function extractChoiceFromElement(el) {
    if (!el) return null;
    var attr = getAttr(el, CHOICE_ATTRS);
    var heading = extractHeading(el);
    var choice = "";

    if (attr) {
      if (isOpaqueCode(attr) && heading) {
        choice = heading;
      } else {
        choice = clean(attr, ${MAX_CHOICE_LEN});
      }
    } else if (heading) {
      choice = heading;
    } else {
      var aria = clean(el.getAttribute && el.getAttribute("aria-label"), 160);
      choice = aria || clean(firstLine(el.innerText || el.textContent || ""), 160);
    }

    if (!choice) return null;
    return {
      choice: choice,
      detail: extractDetail(el, choice)
    };
  }

  function extractChoiceFromInput(input) {
    if (!input) return null;
    var explicit = getAttr(input, CHOICE_ATTRS);
    var container = input.closest
      ? input.closest("label,[data-polaris-choice],[data-choice],[data-option],[data-plan],[class*='option'],[class*='plan'],[class*='card'],li")
      : null;
    if (!container && input.id) {
      try {
        container = document.querySelector('label[for="' + CSS.escape(input.id) + '"]');
      } catch (_) {}
    }

    var heading = container ? extractHeading(container) : "";
    var containerText = container ? clean(firstLine(container.innerText || container.textContent || ""), 160) : "";
    var choice = "";

    if (explicit && !isOpaqueCode(explicit)) {
      choice = clean(explicit, ${MAX_CHOICE_LEN});
    } else if (heading) {
      choice = heading;
    } else if (containerText) {
      choice = containerText;
    } else if (explicit) {
      choice = clean(explicit, ${MAX_CHOICE_LEN});
    } else {
      choice = clean(input.value || "", 160);
    }

    if (!choice) return null;
    return {
      choice: choice,
      detail: container ? extractDetail(container, choice) : ""
    };
  }

  function hasActiveMarker(el) {
    if (!el || el.nodeType !== 1) return false;
    if (
      el.getAttribute("aria-selected") === "true" ||
      el.getAttribute("aria-pressed") === "true" ||
      el.getAttribute("aria-checked") === "true" ||
      el.getAttribute("aria-current") === "true"
    ) {
      return true;
    }
    if (el.classList) {
      for (var i = 0; i < el.classList.length; i++) {
        if (ACTIVE_CLASS_RE.test(el.classList[i])) return true;
      }
    }
    return false;
  }

  function hasSiblingOptions(el) {
    var parent = el && el.parentElement;
    if (!parent || !parent.children || parent.children.length < 2) return false;
    var tag = el.tagName;
    var role = el.getAttribute("role") || "";
    var count = 0;
    for (var i = 0; i < parent.children.length; i++) {
      var sib = parent.children[i];
      if (sib.tagName === tag || (role && sib.getAttribute("role") === role)) {
        count++;
      }
    }
    return count >= 2;
  }

  function hasExplicitChoiceAttr(el) {
    return Boolean(getAttr(el, CHOICE_ATTRS));
  }

  function findInteractiveCandidate(start) {
    var el = start && start.nodeType === 1 ? start : start && start.parentElement;
    var depth = 0;
    var activeFallback = null;
    while (el && el !== document.body && el !== document.documentElement && depth < 7) {
      if (hasExplicitChoiceAttr(el)) return el;
      if (!activeFallback && hasActiveMarker(el) && hasSiblingOptions(el)) {
        activeFallback = el;
      }
      el = el.parentElement;
      depth++;
    }
    return activeFallback;
  }

  function emitCheckboxSummary(source) {
    var boxes = document.querySelectorAll('input[type="checkbox"]:checked');
    if (!boxes || boxes.length === 0) {
      postClear();
      return;
    }
    var labels = [];
    for (var i = 0; i < boxes.length && labels.length < 8; i++) {
      var info = extractChoiceFromInput(boxes[i]);
      if (info && info.choice && labels.indexOf(info.choice) === -1) {
        labels.push(info.choice);
      }
    }
    if (labels.length > 0) {
      postSelect(labels.join("；"), "", source);
    }
  }

  document.addEventListener(
    "change",
    function (event) {
      if (explicitSelection) return;
      var target = event.target;
      if (!target || target.nodeType !== 1) return;
      var tag = target.tagName;
      if (tag === "INPUT" && target.type === "radio" && target.checked) {
        var radioInfo = extractChoiceFromInput(target);
        if (radioInfo) postSelect(radioInfo.choice, radioInfo.detail, "user");
        return;
      }
      if (tag === "SELECT") {
        var opt = target.options && target.options[target.selectedIndex];
        var label = clean((opt && (opt.text || opt.value)) || target.value || "", 160);
        if (label) postSelect(label, "", "user");
        return;
      }
      if (tag === "INPUT" && target.type === "checkbox") {
        emitCheckboxSummary("user");
      }
    },
    true
  );

  document.addEventListener(
    "click",
    function (event) {
      var target = event.target;
      if (!target || explicitSelection) return;
      setTimeout(function () {
        if (explicitSelection) return;
        var el = target.nodeType === 1 ? target : target.parentElement;
        if (!el) return;
        var radio = el.tagName === "INPUT" && el.type === "radio" ? el : (el.closest ? el.closest("label") && el.closest("label").querySelector('input[type="radio"]:checked') : null);
        if (radio && radio.checked) {
          var rInfo = extractChoiceFromInput(radio);
          if (rInfo) {
            postSelect(rInfo.choice, rInfo.detail, "user");
            return;
          }
        }
        var candidate = findInteractiveCandidate(el);
        if (candidate) {
          var info = extractChoiceFromElement(candidate);
          if (info) postSelect(info.choice, info.detail, "user");
        }
      }, 0);
    },
    false
  );

  function detectInitialSelection() {
    if (explicitSelection) return;

    var checkedRadio = document.querySelector('input[type="radio"]:checked');
    if (checkedRadio) {
      var rInfo = extractChoiceFromInput(checkedRadio);
      if (rInfo) {
        postSelect(rInfo.choice, rInfo.detail, "initial");
        return;
      }
    }

    var explicitActive = document.querySelectorAll(
      "[data-polaris-choice],[data-choice],[data-option],[data-plan]"
    );
    for (var i = 0; i < explicitActive.length; i++) {
      if (hasActiveMarker(explicitActive[i])) {
        var eInfo = extractChoiceFromElement(explicitActive[i]);
        if (eInfo) {
          postSelect(eInfo.choice, eInfo.detail, "initial");
          return;
        }
      }
    }

    var ariaActive = document.querySelector(
      '[role="radio"][aria-checked="true"],[role="tab"][aria-selected="true"],[role="option"][aria-selected="true"]'
    );
    if (ariaActive && hasSiblingOptions(ariaActive)) {
      var aInfo = extractChoiceFromElement(ariaActive);
      if (aInfo) {
        postSelect(aInfo.choice, aInfo.detail, "initial");
        return;
      }
    }

    var classActives = document.querySelectorAll(".active,.selected,.is-active,.is-selected,.chosen");
    for (var j = 0; j < classActives.length; j++) {
      var node = classActives[j];
      if (!hasSiblingOptions(node)) continue;
      var parent = node.parentElement;
      if (!parent) continue;
      var activeCount = 0;
      for (var k = 0; k < parent.children.length; k++) {
        if (hasActiveMarker(parent.children[k])) activeCount++;
      }
      if (activeCount === 1) {
        var cInfo = extractChoiceFromElement(node);
        if (cInfo) {
          postSelect(cInfo.choice, cInfo.detail, "initial");
          return;
        }
      }
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", function () {
      setTimeout(detectInitialSelection, 40);
    });
  } else {
    setTimeout(detectInitialSelection, 40);
  }
})();
</script>`;
}

export function injectPreviewBridge(html: string, token: string): string {
  const source = html ?? "";
  if (!source.trim()) return "";
  const script = buildBridgeScript(token);

  const bodyMatches = [...source.matchAll(/<\/body\s*>/gi)];
  if (bodyMatches.length > 0) {
    const last = bodyMatches[bodyMatches.length - 1];
    const idx = last.index ?? -1;
    if (idx >= 0) {
      return `${source.slice(0, idx)}${script}${source.slice(idx)}`;
    }
  }

  const htmlMatches = [...source.matchAll(/<\/html\s*>/gi)];
  if (htmlMatches.length > 0) {
    const last = htmlMatches[htmlMatches.length - 1];
    const idx = last.index ?? -1;
    if (idx >= 0) {
      return `${source.slice(0, idx)}${script}${source.slice(idx)}`;
    }
  }

  return `${source}\n${script}`;
}
