// The desktop containment policy for author HTML. Every preview document goes through here.

/** No network, no frames, no forms. Only inline script and style plus data: and blob: media. */
export const PREVIEW_CSP =
  "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data: blob:; "
  + "media-src data: blob:; font-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; "
  + "base-uri 'none'; form-action 'none';";

/** Never add allow-same-origin: the preview must keep an opaque origin. */
export const PREVIEW_SANDBOX = "allow-scripts";
export const MAX_PREVIEW_CHARS = 2 * 1024 * 1024;

const AUTHOR_POLICY = 'meta[http-equiv="content-security-policy" i], meta[http-equiv="refresh" i], base';

/** Parsing is inert; the result carries exactly one policy, ahead of any author content. */
export function buildPreviewSrcdoc(raw: string): string {
  if (raw.length > MAX_PREVIEW_CHARS) throw new Error("This HTML is too large to preview.");
  const doc = new DOMParser().parseFromString(raw.replace(/^\uFEFF/, ""), "text/html");
  doc.querySelectorAll(AUTHOR_POLICY).forEach(node => node.remove());
  doc.querySelectorAll("template").forEach(template =>
    template.content.querySelectorAll(AUTHOR_POLICY).forEach(node => node.remove()));
  const meta = doc.createElement("meta");
  meta.setAttribute("http-equiv", "Content-Security-Policy");
  meta.setAttribute("content", PREVIEW_CSP);
  doc.head.prepend(meta);
  return "<!doctype html>" + doc.documentElement.outerHTML;
}

export function hasScript(raw: string): boolean {
  return /<script[\s>/]|\son[a-z]+\s*=/i.test(raw);
}
