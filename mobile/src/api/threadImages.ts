import { V1_ROUTES } from '../generated/v1-client';
import type { T3Message } from '../generated/v1-threads';
import { isT3ImageId, t3ImageIds, type ThreadMessage } from './contracts';

// The authenticated daemon resolves both managed uploads and workspace files.
// Never pass a message URL or a host filesystem path to React Native Image.
const API_VERSION = '/v1';
export const MANAGED_UPLOAD_PREFIX = API_VERSION + '/uploads/';
const UPLOAD_ID = /^att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp)$/i;
export const LOCAL_MEDIA_PREFIX = V1_ROUTES.getMediaLocal + '?path=';
const LOCAL_MEDIA = LOCAL_MEDIA_PREFIX;
const T3_PREFIX = V1_ROUTES.getIntegrationsT3AttachmentsId.replace('{id}', '');
export const ABSOLUTE_FILE_PATH = /^(?:(?:[a-z]:|%userprofile%)[\\/]|\/(?!(?:v1|api)\/))/i;
const ABSOLUTE_FILE = ABSOLUTE_FILE_PATH;
const RASTER = /\.(?:png|jpe?g|gif|webp)$/i;
export const STANDALONE_PATH = /^(?:workspace:\/\/|\/|(?:%userprofile%|[a-z]:|uploads|output|media|artifacts|reports|scratch|\.)[\\/])/i;
const STANDALONE = /^(?:file:\/\/\/|workspace:\/\/|\/|(?:%userprofile%|[a-z]:|uploads|output|media|artifacts|reports|scratch|\.)[\\/])/i;
export const MAX_MEDIA_PATH_LENGTH = 4096;
const MAX_PATH_LENGTH = MAX_MEDIA_PATH_LENGTH;
export const IMAGE_BATCH_SIZE = 8;

const BLOCKED_SEGMENTS = new Set([
  '.git', 'node_modules', 'target', '.venv', 'venv', '__pycache__', '.ssh', '.aws',
  '.gnupg', '.azure', '.kube', '.config', '.codex', '.claude', '.gemini',
]);
const RESERVED_DEVICES = new Set([
  'con', 'prn', 'aux', 'nul', 'conin$', 'conout$', 'clock$',
  'com1', 'com2', 'com3', 'com4', 'com5', 'com6', 'com7', 'com8', 'com9',
  'lpt1', 'lpt2', 'lpt3', 'lpt4', 'lpt5', 'lpt6', 'lpt7', 'lpt8', 'lpt9',
]);
const SECRET_FILENAME = new RegExp([
  '^\\.env(?:\\.|$)', '\\.env$', '^(?:local-api(?:\\.staging)?|config)\\.json$',
  '^\\.(?:npmrc|netrc|pypirc|htpasswd)$', '\\.(?:pem|key|p8|p12|pfx|jks|keystore|seed|der|kdbx)$',
  'secret', 'token', 'credential', 'private_key', 'id_(?:rsa|ed25519|dsa|ecdsa)',
].join('|'), 'i');
const WORKSPACE_ROOT_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

export function isValidWorkspaceRoot(root: string): boolean {
  if (!WORKSPACE_ROOT_RE.test(root) || root.includes('..')) return false;
  const low = root.toLowerCase();
  const stem = low.split('.')[0].trim();
  return !BLOCKED_SEGMENTS.has(low) && !RESERVED_DEVICES.has(stem);
}

export function isBlockedPath(path: string): boolean {
  const norm = path.replace(/\\/g, '/');
  if (!norm || /^file:/i.test(norm)) return true;
  const mirror = /(?:^|\/)\.fleet-watch\/ARCHITECTURE_MAP\.md$/i.test(norm);
  let rest: string;
  if (/^workspace:\/\//i.test(norm)) {
    const ws = /^workspace:\/\/([^/]+)\/(.+)$/i.exec(norm);
    if (!ws || !isValidWorkspaceRoot(ws[1])) return true;
    rest = ws[2];
  } else {
    rest = norm.replace(/^(?:[a-z]:\/|%USERPROFILE%\/|\/)/i, '');
  }
  if (!rest || rest.startsWith('/') || rest.includes(':')) return true;
  const parts = rest.split('/').filter(Boolean);
  if (!parts.length) return true;
  for (const part of parts) {
    const trimmed = part.trim();
    const low = trimmed.toLowerCase();
    const stem = low.split('.')[0].trim();
    if (!trimmed || part === '.' || part === '..' || BLOCKED_SEGMENTS.has(low) || RESERVED_DEVICES.has(stem)) {
      return true;
    }
    if (trimmed.startsWith('.') && !(mirror && low === '.fleet-watch')) return true;
  }
  return SECRET_FILENAME.test(parts[parts.length - 1].trim());
}

export function normalizeLocalMediaPath(
  reference: string,
  options: { markdown?: boolean; extensionRe: RegExp; uploadIdRe?: RegExp; allowFileScheme?: boolean },
): string | null {
  const { markdown = false, extensionRe, uploadIdRe, allowFileScheme = false } = options;
  if (!reference || reference.length > MAX_PATH_LENGTH) return null;
  let path = reference.trim();
  if (!allowFileScheme && /^file:/i.test(path)) return null;
  // Absolute paths in text are filenames. Only URL destinations have escapes
  // and query separators. Check separators before decoding a literal %26.
  if (markdown || !ABSOLUTE_FILE.test(path)) {
    if (path.includes('&')) return null;
    if (path.startsWith(LOCAL_MEDIA)) path = path.slice(LOCAL_MEDIA.length).replace(/\+/g, ' ');
    if (allowFileScheme) path = path.replace(/^file:\/\/\//i, '/');
    path = path.replace(/^%userprofile%[\\/]/i, '%25USERPROFILE%25/');
    try { path = decodeURIComponent(path); } catch { return null; }
    if (!allowFileScheme && /^file:/i.test(path)) return null;
  } else {
    path = path.replace(/^%userprofile%[\\/]/i, '%USERPROFILE%/');
  }
  path = path.replace(/\\/g, '/').replace(/^\/(?=[a-z]:\/)/i, '').replace(/^\.\//, '');
  if (!extensionRe.test(path) || /[\x00-\x1f\x7f?#]/.test(path) || path.split('/').includes('..')) return null;
  const upload = /^(?:\/(?:v1|api)\/)?uploads\/(.+)$/.exec(path);
  if (upload && uploadIdRe?.test(upload[1])) path = MANAGED_UPLOAD_PREFIX + upload[1];
  else {
    if (/^(?:\/(?:api|v1)\/|uploads\/)/i.test(path)) return null;
    const rest = path.replace(/^(?:[a-zA-Z]:\/|workspace:\/\/[^/:]+\/|%USERPROFILE%\/|\/)/, '');
    // A decoded literal percent is valid. A remaining escape would need a second decode.
    if (!rest || rest.startsWith('/') || /:|%[a-f0-9]{2}/i.test(rest)) return null;
  }
  return path;
}

export function mediaBasename(reference: string): string {
  let clean = reference.trim();
  if (clean.startsWith(LOCAL_MEDIA)) {
    try { clean = decodeURIComponent(clean.slice(LOCAL_MEDIA.length).replace(/\+/g, ' ')); }
    catch { clean = clean.slice(LOCAL_MEDIA.length); }
  } else if (clean.startsWith(T3_PREFIX)) {
    clean = clean.slice(T3_PREFIX.length);
  }
  clean = clean.replace(/\\/g, '/').replace(/[?#].*$/, '').replace(/\/+$/, '');
  const parts = clean.split('/').filter(Boolean);
  return parts.at(-1) || 'media';
}

function localImagePath(reference: string, markdown = false): string | null {
  return normalizeLocalMediaPath(reference, {
    markdown, extensionRe: RASTER, uploadIdRe: UPLOAD_ID, allowFileScheme: true,
  });
}

export function managedUpload(reference: string) {
  const path = localImagePath(reference);
  return path?.startsWith(MANAGED_UPLOAD_PREFIX) ? path : undefined;
}

export function threadImageRoute(reference: string): string | null {
  if (reference.startsWith(T3_PREFIX)) {
    return isT3ImageId(reference.slice(T3_PREFIX.length)) ? reference : null;
  }
  const path = localImagePath(reference);
  if (!path) return null;
  try { return LOCAL_MEDIA + encodeURIComponent(path); } catch { return null; }
}

export function threadImages(content: string, uploadIds: readonly string[] = [], t3Ids: readonly string[] = [],
  imageRefs: readonly string[] = []): string[] {
  if (!content.includes(T3_PREFIX) && !/\.(?:png|jpe?g|gif|webp)\b/i.test(content)) content = '';
  const images = new Map<string, string>();
  let folder = '';
  let waitingForFolder = false;
  function addPath(raw: string, source: 'text' | 'attached' | 'image' | 'link' = 'text') {
    let reference = raw.trim();
    if (reference.startsWith(T3_PREFIX)) {
      if (source === 'image' && threadImageRoute(reference)) images.set(reference, reference);
      return;
    }
    if (source === 'text' && !STANDALONE.test(reference) && !folder) return;
    if ((source === 'image' || source === 'link') && ABSOLUTE_FILE.test(reference) && /[%&]/.test(reference)) {
      const path = localImagePath(reference, true);
      if (!path) return;
      reference = path;
    }
    if (folder && !reference.startsWith(LOCAL_MEDIA)) {
      // Validate before joining so a folder can't disguise a rejected URL or upload.
      const path = localImagePath(reference);
      if (!path) return;
      if (!/^(?:\/|[a-z]:\/|workspace:\/\/|%USERPROFILE%\/)/i.test(path)) {
        if (/[`"]/.test(reference)) return;
        const relative = reference.replace(/^\.[\\/]/, '');
        if (!relative.startsWith(folder + '/') && !relative.startsWith(folder + '\\')) {
          reference = folder + '/' + (ABSOLUTE_FILE.test(folder) ? path : relative);
        }
      }
    }
    const route = threadImageRoute(reference);
    if (route && !images.has(route)) images.set(route, reference);
  }
  let fence = '';
  for (const line of content.split('\n')) {
    const text = line.trim().replace(/^(?:[-*+]|\d+\.)\s+/, '');
    const marker = /^(~{3,}|`{3,})/.exec(text)?.[1];
    if (marker) {
      folder = '';
      waitingForFolder = false;
      if (!fence) fence = marker;
      else if (marker.startsWith(fence)) fence = '';
      continue;
    }
    if (fence) continue;
    if (text.startsWith('#')) {
      folder = '';
      waitingForFolder = false;
    }
    const label = /^(?:\*\*)?output (?:directory|folder)(?:\*\*)?:\s*(?:\*\*)?\s*(.*)$/i.exec(text);
    if (label || waitingForFolder) {
      const dir = (label ? label[1] : text).replace(/^(["'`])(.+)\1$/, '$2').replace(/[\\/]+$/, '');
      waitingForFolder = !dir;
      folder = STANDALONE.test(dir + '/') && !dir.startsWith(LOCAL_MEDIA) && dir.length < MAX_PATH_LENGTH ? dir : '';
      continue;
    }
    const attached = /^attached file:\s*/i.test(text);
    const bare = text.replace(/^attached file:\s*/i, '').replace(/^(["'`])((?:(?!\1).)+)\1$/, '$2');
    addPath(bare, attached ? 'attached' : 'text');
    for (const match of text.matchAll(/!?\[[^\[\]]*\]\(([^()]+)\)|`([^`]+)`|(?:^|\s)"([^"`\[]+)"|(?:^|\s)'([^'`\[]+)'/g)) {
      if (match[1]) addPath(match[1].replace(/^<(.+)>$/, '$1'), match[0].startsWith('!') ? 'image' : 'link');
      else if (match[2]) addPath(match[2]);
      else if (folder) addPath(match[3] ?? match[4]);
    }
  }
  for (const id of uploadIds) {
    if (UPLOAD_ID.test(id)) addPath(MANAGED_UPLOAD_PREFIX + id, 'attached');
  }
  for (const id of t3Ids) {
    if (isT3ImageId(id)) addPath(T3_PREFIX + id, 'image');
  }
  // A clipped preview can reference managed images only. Do not open a
  // filesystem path, workspace file or external destination from hidden text.
  if (Array.isArray(imageRefs)) for (const ref of imageRefs.slice(0, 16)) {
    if (typeof ref !== 'string' || ref.length > MAX_PATH_LENGTH) continue;
    if (ref.startsWith(T3_PREFIX)) addPath(ref, 'image');
    else if (ref.startsWith(LOCAL_MEDIA)) {
      const path = localImagePath(ref);
      if (path && (/^media\/[a-z0-9_-][a-z0-9_.-]*$/i.test(path) || path.startsWith(MANAGED_UPLOAD_PREFIX))) {
        addPath(ref, 'image');
      }
    }
  }
  return [...images.values()];
}

type ImageMessage = Pick<ThreadMessage, 'content' | 'metadata'> & Partial<Pick<T3Message, 'attachments' | 'image_refs'>>;

/** The costly part: saved messages are scanned once per history change. */
export function historyImages(messages: readonly ImageMessage[]): string[][] {
  return messages.map(message => threadImages(message.content, message.metadata?.upload_ids,
    message.metadata?.t3_image_ids ?? t3ImageIds(message.attachments),
    message.metadata?.image_refs ?? message.image_refs));
}

// The console uses a non-virtualized ScrollView. Start with the newest batch.
export function budgetImageGroups(history: readonly string[][], latestImages: string[]) {
  let remaining = IMAGE_BATCH_SIZE;
  return [...history, latestImages].reverse().map(images => {
    const eager = Math.min(remaining, images.length);
    remaining -= eager;
    return { images, eager };
  }).reverse();
}

export function imageGroups(messages: readonly ImageMessage[], latest?: string) {
  return budgetImageGroups(historyImages(messages), latest === undefined ? [] : threadImages(latest));
}
