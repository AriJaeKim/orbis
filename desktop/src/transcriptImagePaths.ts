import { checkedImageSource, type DaemonImageSource, MANAGED_UPLOAD_PREFIX } from "./daemonMedia";
import { V1_ROUTES } from "./generated/v1-client";

const MEDIA_QUERY = V1_ROUTES.getMediaLocal + "?path=";
const T3_ATTACHMENT_PREFIX = V1_ROUTES.getIntegrationsT3AttachmentsId.replace("{id}", "");
const ROOT = /^(?:\/|[a-z]:\/|workspace:\/\/|%userprofile%\/)/i;
const OUTPUT = /^(?:output|media|artifacts|reports|scratch)\//i;
const QUOTED = /^(["'`])(.+)\1$/;
const TOKEN = /!?\[[^\[\]]*\]\(([^()]+)\)|`([^`]+)`|(?:^|\s)"([^"`]+)"|(?:^|\s)'([^'`]+)'/g;

function normalize(raw: string) {
  if (raw.length > 4096) return "";
  let path = raw.trim();
  const query = path.startsWith(MEDIA_QUERY);
  if (query) path = path.slice(MEDIA_QUERY.length).replace(/\+/g, " ");
  path = path.replace(/^file:\/\/\//i, "/").replace(/^%userprofile%[\\/]/i, "%25USERPROFILE%25/");
  // Filesystem names can contain a literal percent. Decode valid escapes exactly once.
  if (!query) path = path.replace(/%(?![a-f0-9]{2})/gi, "%25");
  try {
    return decodeURIComponent(path).replace(/\\/g, "/").replace(/^\/(?=[a-z]:\/)/i, "")
      .replace(/^\.\//, "").replace(/^(?:\/api\/)?uploads\//, MANAGED_UPLOAD_PREFIX);
  } catch {
    return "";
  }
}

/** Parse one message at a time. A folder never carries into a new reply or code block. */
export function imageSources(text: string, images: readonly DaemonImageSource[] = []) {
  const sources = new Map<string, DaemonImageSource>();
  function add(source: DaemonImageSource) {
    try {
      const checked = checkedImageSource(source);
      sources.set(checked.kind + ":" + checked.value, checked);
    } catch {
      // Leave rejected references as text.
    }
  }
  images.forEach(add);
  if (!/\.(?:png|jpe?g|gif|webp)\b/i.test(text) && !text.includes(T3_ATTACHMENT_PREFIX)) return Array.from(sources);

  let folder = "";
  let waiting = false;
  let fence = "";
  function candidate(raw: string, explicit: boolean) {
    if (raw.startsWith(T3_ATTACHMENT_PREFIX)) {
      add({ kind: "t3", value: raw.slice(T3_ATTACHMENT_PREFIX.length) });
      return;
    }
    let value = normalize(raw);
    if (!value || !/\.(?:png|jpe?g|gif|webp)$/i.test(value)) return;
    if (!ROOT.test(value)) {
      if (folder && !raw.startsWith(MEDIA_QUERY) && !value.startsWith(folder + "/")) {
        value = folder + "/" + value;
      } else if (!explicit && !folder && !OUTPUT.test(value) && !/^\.[\\/]/.test(raw) && !raw.startsWith(MEDIA_QUERY)) {
        return;
      }
    }
    add({ kind: "local", value });
  }

  for (const line of text.split(/\r\n?|\n/)) {
    const part = line.trim().replace(/^(?:[-*+]|\d+\.)\s+/, "");
    if (!part) continue;
    const marker = /^(~{3,}|`{3,})/.exec(part)?.[1];
    if (marker) {
      if (!fence || marker.startsWith(fence)) fence = fence ? "" : marker;
      folder = "";
      waiting = false;
      continue;
    }
    if (fence) continue;
    if (part.startsWith("#")) {
      folder = "";
      waiting = false;
    }
    const label = /^(?:\*\*)?output (?:directory|folder)(?:\*\*)?\s*:\s*(?:\*\*)?\s*(.*)$/i.exec(part);
    if (label || waiting) {
      const raw = (label?.[1] ?? part).replace(QUOTED, "$2");
      waiting = !raw;
      const dir = normalize(raw).replace(/\/+$/, "");
      folder = ROOT.test(dir + "/") || OUTPUT.test(dir + "/") || /^\.[\\/]/.test(raw) ? dir : "";
      continue;
    }
    const bare = part.replace(/^attached file:\s*/i, "");
    let token = false;
    for (const match of bare.matchAll(TOKEN)) {
      token = true;
      const path = match[1]?.replace(/^<(.+)>$/, "$1") ?? match[2] ?? match[3] ?? match[4];
      candidate(path, !!match[1] || bare !== part);
    }
    if (!token) candidate(bare, bare !== part);
  }
  return Array.from(sources);
}
