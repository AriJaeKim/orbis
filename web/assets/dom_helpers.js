// Shared signature-distinct DOM builder helpers for deferred web panels and bundles.
// Never conflates (tag, className, text) with (tag, text, className), and never assigns
// raw markup properties or string inline event attributes.
(function (root) {
  "use strict";

  const BLOCKED_PROP_RE = /^(?:(?:inner|outer)html|srcdoc)$/i;
  const PROTO_KEYS = new Set(["__proto__", "constructor", "prototype"]);
  const BOOLEAN_ATTRS = new Set([
    "allowfullscreen",
    "async",
    "autofocus",
    "autoplay",
    "checked",
    "controls",
    "default",
    "defer",
    "disabled",
    "formnovalidate",
    "hidden",
    "inert",
    "ismap",
    "itemscope",
    "loop",
    "multiple",
    "muted",
    "nomodule",
    "novalidate",
    "open",
    "playsinline",
    "readonly",
    "required",
    "reversed",
    "selected",
    "truespeed",
  ]);

  function resolveDoc(doc) {
    if (doc && typeof doc.createElement === "function") return doc;
    if (typeof document !== "undefined" && document && typeof document.createElement === "function") {
      return document;
    }
    if (root && root.document && typeof root.document.createElement === "function") {
      return root.document;
    }
    throw new TypeError("fwDomHelpers: document with createElement is required");
  }

  function isPlainObject(value) {
    return typeof value === "object" && value !== null && !Array.isArray(value);
  }

  function fwElClassText(tag, className, text, doc = undefined) {
    const node = resolveDoc(doc).createElement(tag);
    if (className) node.className = String(className);
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function fwElTextClass(tag, text, className, doc = undefined) {
    const node = resolveDoc(doc).createElement(tag);
    if (text !== undefined && text !== null) node.textContent = String(text);
    if (className) node.className = String(className);
    return node;
  }

  function applyStyle(node, value) {
    if (typeof value === "string") {
      if (node.style && typeof node.style === "object") {
        node.style.cssText = value;
      } else if (typeof node.setAttribute === "function" && !("style" in node)) {
        node.setAttribute("style", value);
      } else {
        node.style = value;
        if (typeof node.setAttribute === "function") node.setAttribute("style", value);
      }
    } else if (isPlainObject(value) && node.style && typeof node.style === "object") {
      for (const [sk, sv] of Object.entries(value)) {
        if (sv !== undefined && !PROTO_KEYS.has(sk)) node.style[sk] = sv;
      }
    }
  }

  function fwDocElProps(doc, tag, props, children) {
    const d = resolveDoc(doc);
    const node = d.createElement(tag);
    if (isPlainObject(props)) {
      for (const [key, value] of Object.entries(props)) {
        if (value === undefined || PROTO_KEYS.has(key) || BLOCKED_PROP_RE.test(key)) continue;
        if (key === "class" || key === "className") {
          if (value !== null && value !== false) node.className = String(value);
        } else if (key === "text") {
          if (value !== null && value !== false) node.textContent = String(value);
        } else if (key === "textContent") {
          if (value !== null) node.textContent = String(value);
        } else if (key === "style") {
          applyStyle(node, value);
        } else if ((key === "dataset" || key === "data") && isPlainObject(value)) {
          if (!node.dataset) node.dataset = {};
          for (const [dk, dv] of Object.entries(value)) {
            if (dv !== undefined && dv !== null && !PROTO_KEYS.has(dk)) node.dataset[dk] = String(dv);
          }
        } else if (key === "attrs" && isPlainObject(value)) {
          for (const [ak, av] of Object.entries(value)) {
            if (av === undefined || av === null || PROTO_KEYS.has(ak) || BLOCKED_PROP_RE.test(ak) || /^on/i.test(ak)) {
              continue;
            }
            if (typeof node.setAttribute === "function") node.setAttribute(ak, String(av));
            else node[ak] = String(av);
          }
        } else if (key === "props" && isPlainObject(value)) {
          for (const [pk, pv] of Object.entries(value)) {
            if (pv === undefined || PROTO_KEYS.has(pk) || BLOCKED_PROP_RE.test(pk)) continue;
            if (/^on/i.test(pk) && pk.length > 2 && typeof pv !== "function") continue;
            node[pk] = pv;
          }
        } else if (key === "on" && isPlainObject(value)) {
          for (const [ev, handler] of Object.entries(value)) {
            if (typeof handler === "function" && typeof node.addEventListener === "function") {
              node.addEventListener(ev, handler);
            }
          }
        } else if (/^on/i.test(key) && key.length > 2) {
          if (typeof value === "function") {
            const eventName = key.slice(2).toLowerCase();
            if (typeof node.addEventListener === "function") node.addEventListener(eventName, value);
            else node[key.toLowerCase()] = value;
          }
        } else if (key === "role") {
          if (value !== null && value !== false) {
            if (typeof node.setAttribute === "function") node.setAttribute("role", String(value));
            if (!("role" in node)) node.role = String(value);
          }
        } else if (key === "required" || BOOLEAN_ATTRS.has(key.toLowerCase())) {
          if (value === "" || value === true) {
            if (typeof node.setAttribute === "function") node.setAttribute(key, "");
            else node[key] = true;
          } else if (value !== null && value !== false) {
            node[key] = value;
          }
        } else if (key.includes("-") || key === "for" || key === "list" || key === "maxlength" || key === "spellcheck") {
          if (value !== null && value !== false) {
            const attrVal = value === true ? "" : String(value);
            if (typeof node.setAttribute === "function") node.setAttribute(key, attrVal);
            else node[key] = attrVal;
          }
        } else if (value === null && key in node) {
          continue;
        } else {
          node[key] = value;
        }
      }
    }
    if (children) {
      for (const child of children) {
        if (child === null || child === undefined || child === false) continue;
        if (typeof node.append === "function") {
          node.append(child);
        } else if (typeof node.appendChild === "function") {
          node.appendChild(
            typeof child === "string" && typeof d.createTextNode === "function"
              ? d.createTextNode(child)
              : child
          );
        }
      }
    }
    return node;
  }

  function fwElProps(tag, props, children) {
    return fwDocElProps(resolveDoc(undefined), tag, props, children);
  }

  const helpers = Object.freeze({
    fwElClassText,
    fwElTextClass,
    fwElProps,
    fwDocElProps,
  });

  if (root && typeof root === "object") {
    root.fwElClassText = fwElClassText;
    root.fwElTextClass = fwElTextClass;
    root.fwElProps = fwElProps;
    root.fwDocElProps = fwDocElProps;
    root.fwDomHelpers = helpers;
  }
  if (typeof window !== "undefined" && window && window !== root) {
    window.fwElClassText = fwElClassText;
    window.fwElTextClass = fwElTextClass;
    window.fwElProps = fwElProps;
    window.fwDocElProps = fwDocElProps;
    window.fwDomHelpers = helpers;
  }
  if (typeof module === "object" && module && module.exports) {
    module.exports = helpers;
  }
})(typeof globalThis !== "undefined" ? globalThis : typeof window !== "undefined" ? window : this);
