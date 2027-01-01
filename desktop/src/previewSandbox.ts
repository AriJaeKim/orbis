// The desktop containment policy for author HTML. Every preview document goes through here.

/** No network, no frames, no forms. Only inline script and style plus data: and blob: media. */
export const PREVIEW_CSP =
  "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data: blob:; "
  + "media-src data: blob:; font-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; "
  + "base-uri 'none'; form-action 'none';";

/** Never add allow-same-origin: the preview must keep an opaque origin. */
export const PREVIEW_SANDBOX = "allow-scripts";
/** Inline source cap. A file the daemon read may be larger, up to its own file limit. */
export const MAX_PREVIEW_CHARS = 2 * 1024 * 1024;
export const MAX_FILE_PREVIEW_CHARS = 25 * 1024 * 1024;

export const PREVIEW_LINK_MESSAGE = "orbis-preview-link";
/**
 * The only script the desktop app's own policy lets run in a preview: tauri.conf.json allows it by
 * hash, so a change here needs the new hash there. It reads the raw attribute, since a relative
 * link would resolve against the app, and hands http(s) links to the card. An in-page link scrolls:
 * following it would load the app's own address in the frame, which the policy refuses. Other links
 * do nothing.
 */
export const PREVIEW_LINK_SCRIPT = `addEventListener("click",function(e){`
  + `var t=e.target,a=t&&t.closest&&t.closest("a,area");if(!a)return;`
  + `var h=a.getAttribute("href");if(h===null)h=a.getAttribute("xlink:href");if(h===null)return;`
  + `e.preventDefault();h=h.trim();if(h==="#"){scrollTo(0,0);return}`
  + `if(h.charAt(0)==="#"){var i=h.slice(1);try{i=decodeURIComponent(i)}catch(x){}`
  + `var n=document.getElementById(i)||document.getElementsByName(i)[0];if(n)n.scrollIntoView();else if(i.toLowerCase()==="top")scrollTo(0,0);return}`
  + `if(/^https?:\\/\\//i.test(h)){try{new URL(h)}catch(x){return}parent.postMessage({type:"${PREVIEW_LINK_MESSAGE}",href:h},"*")}},true);`;

const MARKER_PREFIX = /^\s*(?:<!--\s*orbis_html_(?:preview|render)\s*-->\s*)+/i;
const FULL_DOCUMENT = /^\s*(?:<!doctype\s+html\b|<html\b)/i;
const FRAGMENT_TAG = /^<[a-z][a-z0-9-]*(?:[\s/>]|$)/i;

/**
 * The daemon accepts whole documents only. As in fw-mcp and the web app, drop the
 * preview marker and wrap a bare fragment; anything else goes through to be refused.
 */
export function previewDocument(raw: string): string {
  const cleaned = raw.replace(/^\uFEFF/, "").replace(MARKER_PREFIX, "");
  if (FULL_DOCUMENT.test(cleaned) || !FRAGMENT_TAG.test(cleaned.trim())) return cleaned;
  return `<!doctype html><html><head><meta charset="utf-8"></head><body>${cleaned}</body></html>`;
}

const AUTHOR_POLICY = 'meta[http-equiv="content-security-policy" i], meta[http-equiv="refresh" i], base';

/** Template content is a separate fragment that querySelectorAll skips, so walk every level. */
function stripAuthorPolicy(root: ParentNode): void {
  const pending = [root];
  for (let node = pending.pop(); node; node = pending.pop()) {
    node.querySelectorAll(AUTHOR_POLICY).forEach(policy => policy.remove());
    node.querySelectorAll("template").forEach(template => pending.push(template.content));
  }
}

/** Parsing is inert; the result carries exactly one policy, ahead of any author content. */
export function buildPreviewSrcdoc(raw: string, maxChars: number = MAX_PREVIEW_CHARS): string {
  if (raw.length > maxChars) throw new Error("This HTML is too large to preview.");
  const doc = new DOMParser().parseFromString(raw.replace(/^\uFEFF/, ""), "text/html");
  stripAuthorPolicy(doc);
  const meta = doc.createElement("meta");
  meta.setAttribute("http-equiv", "Content-Security-Policy");
  meta.setAttribute("content", PREVIEW_CSP);
  const links = doc.createElement("script");
  links.textContent = PREVIEW_LINK_SCRIPT;
  doc.head.prepend(meta, links);
  return "<!doctype html>" + doc.documentElement.outerHTML;
}

export function hasScript(raw: string): boolean {
  return /<script[\s>/]|\son[a-z]+\s*=/i.test(raw);
}
