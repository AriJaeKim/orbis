/**
 * Pure model, HTTPS MagicDNS URL validator, and zero-dependency ISO/IEC 18004
 * Byte-mode QR code matrix generator (Versions 1..14, Error Correction Level M).
 */

export const MAX_PAIRING_URL_BYTES = 362;
export const QR_QUIET_ZONE_MODULES = 4;

export type TailscaleUrlErrorCode =
  | "empty"
  | "control_chars"
  | "unsafe_scheme"
  | "non_https"
  | "invalid_url"
  | "credentials_in_url"
  | "non_magicdns_host"
  | "url_too_long";

export interface ParsedMagicDnsUrl {
  /** Canonical normalized HTTPS URL string. */
  normalizedUrl: string;
  /** Lowercased MagicDNS FQDN, e.g. "workstation.tail12345.ts.net". */
  hostname: string;
  /** Leading machine label, e.g. "workstation". */
  machineName: string;
  /** Tailnet label immediately preceding ".ts.net", e.g. "tail12345". */
  tailnetName: string;
  /** Explicit non-default port if present, else null. */
  port: string | null;
  /** Path + query + hash portion. */
  pathAndQuery: string;
  /** UTF-8 encoded byte length of normalizedUrl. */
  byteLength: number;
}

export type TailscaleUrlValidation =
  | { valid: true; parsed: ParsedMagicDnsUrl; errorCode: null; error: null }
  | { valid: false; parsed: null; errorCode: TailscaleUrlErrorCode; error: string };

export interface QrMatrix {
  /** QR symbol version (1..14). */
  version: number;
  /** Error correction level (always "M"). */
  ecLevel: "M";
  /** Selected ISO mask pattern (0..7). */
  mask: number;
  /** Matrix width and height in modules (excluding quiet zone). */
  size: number;
  /** Quiet zone thickness in modules on each side. */
  quietZone: number;
  /** Row-major boolean cells (`true` = dark module, `false` = light module). */
  modules: readonly (readonly boolean[])[];
}

export interface PhoneSetupTip {
  id: string;
  title: string;
  detail: string;
}

export const DEFAULT_PHONE_SETUP_TIPS: readonly PhoneSetupTip[] = [
  {
    id: "install-tailscale",
    title: "Sign in to Tailscale on your phone",
    detail: "Install Tailscale from the App Store or Google Play and sign in to the same tailnet as this desktop.",
  },
  {
    id: "connect-vpn",
    title: "Turn on the Tailscale VPN toggle",
    detail: "Confirm Tailscale shows Connected before scanning or opening the MagicDNS pairing link.",
  },
  {
    id: "scan-or-paste",
    title: "Scan the QR code or paste the HTTPS URL",
    detail: "Use your phone camera to scan the code above, or tap Copy URL and open it on your phone.",
  },
  {
    id: "verify-https",
    title: "Keep MagicDNS & HTTPS enabled",
    detail: "Pairing requires a valid https://<pc>.<tailnet>.ts.net address so traffic stays end-to-end encrypted.",
  },
];

const UNSAFE_SCHEMES = new Set([
  "javascript",
  "data",
  "vbscript",
  "file",
  "blob",
  "about",
]);

const DNS_LABEL_RE = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const SCHEME_PREFIX_RE = /^([a-zA-Z][a-zA-Z0-9+.-]*):/;
const CONTROL_OR_SPACE_RE = /[\u0000-\u0020\u007f-\u009f]/;

function utf8Bytes(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

function hasAuthorityAtSign(rawUrl: string): boolean {
  const afterScheme = rawUrl.indexOf("://");
  if (afterScheme === -1) return false;
  const start = afterScheme + 3;
  let end = rawUrl.length;
  for (const delim of ["/", "?", "#"]) {
    const idx = rawUrl.indexOf(delim, start);
    if (idx !== -1 && idx < end) end = idx;
  }
  return rawUrl.slice(start, end).includes("@");
}

function isValidMagicDnsHostname(hostname: string): {
  ok: boolean;
  machineName: string;
  tailnetName: string;
} {
  if (!hostname || hostname.length > 253 || hostname.endsWith(".")) {
    return { ok: false, machineName: "", tailnetName: "" };
  }
  const lower = hostname.toLowerCase();
  const labels = lower.split(".");
  // Tailscale MagicDNS FQDN requires at least <machine>.<tailnet>.ts.net (4 labels).
  if (labels.length < 4) {
    return { ok: false, machineName: "", tailnetName: "" };
  }
  if (labels[labels.length - 2] !== "ts" || labels[labels.length - 1] !== "net") {
    return { ok: false, machineName: "", tailnetName: "" };
  }
  for (const label of labels) {
    if (!DNS_LABEL_RE.test(label) || label.startsWith("xn--")) {
      return { ok: false, machineName: "", tailnetName: "" };
    }
  }
  const machineName = labels[0] ?? "";
  const tailnetName = labels[labels.length - 3] ?? "";
  return { ok: true, machineName, tailnetName };
}

/**
 * Validates an HTTPS Tailscale MagicDNS pairing URL.
 * Rejects unsafe schemes (`javascript:`, `data:`, etc.), non-HTTPS URLs,
 * embedded credentials (`user:pass@` or `@` in authority), non-MagicDNS hosts,
 * control characters/whitespace, and URLs exceeding QR capacity.
 */
export function validateTailscalePairingUrl(rawInput: string | null | undefined): TailscaleUrlValidation {
  if (typeof rawInput !== "string") {
    return {
      valid: false,
      parsed: null,
      errorCode: "empty",
      error: "Enter an HTTPS Tailscale MagicDNS pairing URL (https://<pc>.<tailnet>.ts.net).",
    };
  }

  const trimmed = rawInput.trim();
  if (trimmed.length === 0) {
    return {
      valid: false,
      parsed: null,
      errorCode: "empty",
      error: "Enter an HTTPS Tailscale MagicDNS pairing URL (https://<pc>.<tailnet>.ts.net).",
    };
  }

  if (CONTROL_OR_SPACE_RE.test(trimmed)) {
    return {
      valid: false,
      parsed: null,
      errorCode: "control_chars",
      error: "Pairing URL cannot contain spaces or control characters.",
    };
  }

  const schemeMatch = SCHEME_PREFIX_RE.exec(trimmed);
  if (schemeMatch) {
    const scheme = schemeMatch[1].toLowerCase();
    if (UNSAFE_SCHEMES.has(scheme)) {
      return {
        valid: false,
        parsed: null,
        errorCode: "unsafe_scheme",
        error: `Blocked unsafe "${scheme}:" URL scheme. Only HTTPS MagicDNS pairing URLs are allowed.`,
      };
    }
    if (scheme !== "https") {
      return {
        valid: false,
        parsed: null,
        errorCode: "non_https",
        error: `Pairing URL must use https:// (received "${scheme}:").`,
      };
    }
  } else {
    return {
      valid: false,
      parsed: null,
      errorCode: "non_https",
      error: "Pairing URL must start with https:// (HTTPS).",
    };
  }

  if (!trimmed.toLowerCase().startsWith("https://")) {
    return {
      valid: false,
      parsed: null,
      errorCode: "invalid_url",
      error: "Pairing URL must be a full HTTPS URL (https://<pc>.<tailnet>.ts.net).",
    };
  }

  if (hasAuthorityAtSign(trimmed)) {
    return {
      valid: false,
      parsed: null,
      errorCode: "credentials_in_url",
      error: "Credentials in the URL (user:pass@host) are not allowed for security.",
    };
  }

  let parsedUrl: URL;
  try {
    parsedUrl = new URL(trimmed);
  } catch {
    return {
      valid: false,
      parsed: null,
      errorCode: "invalid_url",
      error: "Pairing URL is not a valid URL.",
    };
  }

  if (parsedUrl.protocol !== "https:") {
    return {
      valid: false,
      parsed: null,
      errorCode: "non_https",
      error: "Pairing URL must use the https:// protocol.",
    };
  }

  if (parsedUrl.username !== "" || parsedUrl.password !== "") {
    return {
      valid: false,
      parsed: null,
      errorCode: "credentials_in_url",
      error: "Credentials in the URL (user:pass@host) are not allowed for security.",
    };
  }

  const hostCheck = isValidMagicDnsHostname(parsedUrl.hostname);
  if (!hostCheck.ok) {
    return {
      valid: false,
      parsed: null,
      errorCode: "non_magicdns_host",
      error: "Host must be a Tailscale MagicDNS name ending in <machine>.<tailnet>.ts.net.",
    };
  }

  const normalizedUrl = parsedUrl.toString();
  const byteLength = utf8Bytes(normalizedUrl).length;
  if (byteLength > MAX_PAIRING_URL_BYTES) {
    return {
      valid: false,
      parsed: null,
      errorCode: "url_too_long",
      error: `Pairing URL is too long for a scannable QR code (${byteLength} bytes; max ${MAX_PAIRING_URL_BYTES}).`,
    };
  }

  return {
    valid: true,
    parsed: {
      normalizedUrl,
      hostname: parsedUrl.hostname.toLowerCase(),
      machineName: hostCheck.machineName,
      tailnetName: hostCheck.tailnetName,
      port: parsedUrl.port ? parsedUrl.port : null,
      pathAndQuery: `${parsedUrl.pathname}${parsedUrl.search}${parsedUrl.hash}`,
      byteLength,
    },
    errorCode: null,
    error: null,
  };
}

// ============================================================================
// Zero-Dependency ISO/IEC 18004 QR Code Encoder (Byte Mode, EC Level M, v1..14)
// ============================================================================

interface VersionSpecM {
  version: number;
  totalCodewords: number;
  ecPerBlock: number;
  numBlocks: number;
  alignmentCenters: readonly number[];
}

const VERSION_SPECS_M: readonly VersionSpecM[] = [
  { version: 1, totalCodewords: 26, ecPerBlock: 10, numBlocks: 1, alignmentCenters: [] },
  { version: 2, totalCodewords: 44, ecPerBlock: 16, numBlocks: 1, alignmentCenters: [6, 18] },
  { version: 3, totalCodewords: 70, ecPerBlock: 26, numBlocks: 1, alignmentCenters: [6, 22] },
  { version: 4, totalCodewords: 100, ecPerBlock: 18, numBlocks: 2, alignmentCenters: [6, 26] },
  { version: 5, totalCodewords: 134, ecPerBlock: 24, numBlocks: 2, alignmentCenters: [6, 30] },
  { version: 6, totalCodewords: 172, ecPerBlock: 16, numBlocks: 4, alignmentCenters: [6, 34] },
  { version: 7, totalCodewords: 196, ecPerBlock: 18, numBlocks: 4, alignmentCenters: [6, 22, 38] },
  { version: 8, totalCodewords: 242, ecPerBlock: 22, numBlocks: 4, alignmentCenters: [6, 24, 42] },
  { version: 9, totalCodewords: 292, ecPerBlock: 22, numBlocks: 5, alignmentCenters: [6, 26, 46] },
  { version: 10, totalCodewords: 346, ecPerBlock: 26, numBlocks: 5, alignmentCenters: [6, 28, 50] },
  { version: 11, totalCodewords: 404, ecPerBlock: 30, numBlocks: 5, alignmentCenters: [6, 30, 54] },
  { version: 12, totalCodewords: 466, ecPerBlock: 22, numBlocks: 8, alignmentCenters: [6, 32, 58] },
  { version: 13, totalCodewords: 532, ecPerBlock: 22, numBlocks: 9, alignmentCenters: [6, 34, 62] },
  { version: 14, totalCodewords: 581, ecPerBlock: 24, numBlocks: 9, alignmentCenters: [6, 26, 46, 66] },
];

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);
(() => {
  let x = 1;
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) {
    GF_EXP[i] = GF_EXP[i - 255];
  }
})();

function gfMul(a: number, b: number): number {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function rsGeneratorPoly(degree: number): Uint8Array {
  let poly = new Uint8Array([1]);
  for (let root = 0; root < degree; root++) {
    const next = new Uint8Array(poly.length + 1);
    const alpha = GF_EXP[root];
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], alpha);
    }
    poly = next;
  }
  return poly;
}

function rsComputeRemainder(data: Uint8Array, ecCount: number, gen: Uint8Array): Uint8Array {
  const rem = new Uint8Array(ecCount);
  for (let i = 0; i < data.length; i++) {
    const factor = data[i] ^ rem[0];
    for (let j = 0; j < ecCount - 1; j++) {
      rem[j] = rem[j + 1];
    }
    rem[ecCount - 1] = 0;
    if (factor !== 0) {
      for (let j = 0; j < ecCount; j++) {
        rem[j] ^= gfMul(gen[j + 1], factor);
      }
    }
  }
  return rem;
}

function byteCapacityForSpec(spec: VersionSpecM): number {
  const dataCodewords = spec.totalCodewords - spec.ecPerBlock * spec.numBlocks;
  const headerBits = 4 + (spec.version < 10 ? 8 : 16);
  return Math.floor((dataCodewords * 8 - headerBits) / 8);
}

function selectVersionSpec(byteLength: number): VersionSpecM {
  for (const spec of VERSION_SPECS_M) {
    if (byteLength <= byteCapacityForSpec(spec)) {
      return spec;
    }
  }
  throw new RangeError(
    `Payload of ${byteLength} bytes exceeds max QR Level M capacity (${MAX_PAIRING_URL_BYTES} bytes).`,
  );
}

function buildDataCodewords(payload: Uint8Array, spec: VersionSpecM): Uint8Array {
  const dataCodewordsCount = spec.totalCodewords - spec.ecPerBlock * spec.numBlocks;
  const capacityBits = dataCodewordsCount * 8;
  const bits: number[] = [];

  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i--) {
      bits.push((val >>> i) & 1);
    }
  };

  // Byte mode indicator: 0100
  pushBits(0b0100, 4);
  // Character count indicator: 8 bits for v1..9, 16 bits for v10..26
  pushBits(payload.length, spec.version < 10 ? 8 : 16);
  for (let i = 0; i < payload.length; i++) {
    pushBits(payload[i], 8);
  }

  // Up to 4-bit terminator
  const terminatorLen = Math.min(4, capacityBits - bits.length);
  for (let i = 0; i < terminatorLen; i++) bits.push(0);

  // Pad to byte boundary
  while (bits.length % 8 !== 0) bits.push(0);

  const out = new Uint8Array(dataCodewordsCount);
  const byteCount = bits.length / 8;
  for (let i = 0; i < byteCount; i++) {
    let b = 0;
    for (let k = 0; k < 8; k++) {
      b = (b << 1) | bits[i * 8 + k];
    }
    out[i] = b;
  }

  // Pad bytes alternating 0xEC and 0x11
  let padToggle = 0;
  for (let i = byteCount; i < dataCodewordsCount; i++) {
    out[i] = padToggle === 0 ? 0xec : 0x11;
    padToggle ^= 1;
  }
  return out;
}

function buildInterleavedCodewords(data: Uint8Array, spec: VersionSpecM): Uint8Array {
  const { numBlocks, ecPerBlock, totalCodewords } = spec;
  const shortLen = Math.floor(data.length / numBlocks);
  const numLong = data.length % numBlocks;
  const numShort = numBlocks - numLong;

  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  const gen = rsGeneratorPoly(ecPerBlock);

  let offset = 0;
  for (let b = 0; b < numBlocks; b++) {
    const len = shortLen + (b >= numShort ? 1 : 0);
    const block = data.slice(offset, offset + len);
    offset += len;
    dataBlocks.push(block);
    ecBlocks.push(rsComputeRemainder(block, ecPerBlock, gen));
  }

  const result = new Uint8Array(totalCodewords);
  let pos = 0;
  const maxDataLen = shortLen + (numLong > 0 ? 1 : 0);
  for (let i = 0; i < maxDataLen; i++) {
    for (let b = 0; b < numBlocks; b++) {
      if (i < dataBlocks[b].length) {
        result[pos++] = dataBlocks[b][i];
      }
    }
  }
  for (let i = 0; i < ecPerBlock; i++) {
    for (let b = 0; b < numBlocks; b++) {
      result[pos++] = ecBlocks[b][i];
    }
  }
  return result;
}

function computeFormatBitsM(mask: number): number {
  // EC Level M format indicator is 0b00.
  const data = (0b00 << 3) | (mask & 0x7);
  let rem = data;
  for (let i = 0; i < 10; i++) {
    rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
  }
  return ((data << 10) | rem) ^ 0x5412;
}

function computeVersionBits(version: number): number {
  let rem = version;
  for (let i = 0; i < 12; i++) {
    rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
  }
  return (version << 12) | rem;
}

function maskMatches(mask: number, r: number, c: number): boolean {
  switch (mask) {
    case 0:
      return (r + c) % 2 === 0;
    case 1:
      return r % 2 === 0;
    case 2:
      return c % 3 === 0;
    case 3:
      return (r + c) % 3 === 0;
    case 4:
      return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0;
    case 5:
      return ((r * c) % 2) + ((r * c) % 3) === 0;
    case 6:
      return (((r * c) % 2) + ((r * c) % 3)) % 2 === 0;
    case 7:
      return (((r + c) % 2) + ((r * c) % 3)) % 2 === 0;
    default:
      return false;
  }
}

function createFunctionGrid(spec: VersionSpecM): { modules: boolean[][]; isFunction: boolean[][] } {
  const size = spec.version * 4 + 17;
  const modules: boolean[][] = Array.from({ length: size }, () => Array<boolean>(size).fill(false));
  const isFunction: boolean[][] = Array.from({ length: size }, () => Array<boolean>(size).fill(false));

  const setFn = (r: number, c: number, dark: boolean) => {
    if (r < 0 || r >= size || c < 0 || c >= size) return;
    modules[r][c] = dark;
    isFunction[r][c] = true;
  };

  // Timing strips (row 6 and col 6)
  for (let i = 0; i < size; i++) {
    setFn(6, i, i % 2 === 0);
    setFn(i, 6, i % 2 === 0);
  }

  // Three finder patterns + 1-module light separators
  const drawFinder = (top: number, left: number) => {
    for (let dr = -1; dr <= 7; dr++) {
      for (let dc = -1; dc <= 7; dc++) {
        const r = top + dr;
        const c = left + dc;
        if (r < 0 || r >= size || c < 0 || c >= size) continue;
        const dist = Math.max(Math.abs(dr - 3), Math.abs(dc - 3));
        const dark = dist !== 2 && dist !== 4;
        setFn(r, c, dark);
      }
    }
  };
  drawFinder(0, 0);
  drawFinder(0, size - 7);
  drawFinder(size - 7, 0);

  // Alignment patterns (skipping the three finder corners)
  const centers = spec.alignmentCenters;
  for (let i = 0; i < centers.length; i++) {
    for (let j = 0; j < centers.length; j++) {
      const isTopLeft = i === 0 && j === 0;
      const isTopRight = i === 0 && j === centers.length - 1;
      const isBottomLeft = i === centers.length - 1 && j === 0;
      if (isTopLeft || isTopRight || isBottomLeft) continue;
      const cr = centers[i];
      const cc = centers[j];
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          const dist = Math.max(Math.abs(dr), Math.abs(dc));
          setFn(cr + dr, cc + dc, dist !== 1);
        }
      }
    }
  }

  // Reserve format info cells & fixed dark module
  drawFormatBitsOnGrid(modules, isFunction, size, 0);
  setFn(size - 8, 8, true);

  // Version info blocks for v >= 7
  if (spec.version >= 7) {
    const vBits = computeVersionBits(spec.version);
    for (let i = 0; i < 18; i++) {
      const bit = ((vBits >>> i) & 1) !== 0;
      const a = size - 11 + (i % 3);
      const b = Math.floor(i / 3);
      setFn(a, b, bit);
      setFn(b, a, bit);
    }
  }

  return { modules, isFunction };
}

function drawFormatBitsOnGrid(
  modules: boolean[][],
  isFunction: boolean[][],
  size: number,
  mask: number,
): void {
  const bits = computeFormatBitsM(mask);
  const setFn = (r: number, c: number, dark: boolean) => {
    modules[r][c] = dark;
    isFunction[r][c] = true;
  };

  for (let i = 0; i <= 5; i++) {
    const bit = ((bits >>> i) & 1) !== 0;
    setFn(i, 8, bit);
    setFn(8, size - 1 - i, bit);
  }
  const b6 = ((bits >>> 6) & 1) !== 0;
  setFn(7, 8, b6);
  setFn(8, size - 7, b6);

  const b7 = ((bits >>> 7) & 1) !== 0;
  setFn(8, 8, b7);
  setFn(8, size - 8, b7);

  const b8 = ((bits >>> 8) & 1) !== 0;
  setFn(8, 7, b8);
  setFn(size - 7, 8, b8);

  for (let i = 9; i <= 14; i++) {
    const bit = ((bits >>> i) & 1) !== 0;
    setFn(8, 14 - i, bit);
    setFn(size - 15 + i, 8, bit);
  }
}

function placeDataCodewords(
  modules: boolean[][],
  isFunction: boolean[][],
  codewords: Uint8Array,
): void {
  const size = modules.length;
  let bitIdx = 0;
  const totalBits = codewords.length * 8;
  let upward = true;

  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step;
      for (let dc = 0; dc < 2; dc++) {
        const c = right - dc;
        if (isFunction[r][c]) continue;
        let dark = false;
        if (bitIdx < totalBits) {
          dark = ((codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1) !== 0;
          bitIdx++;
        }
        modules[r][c] = dark;
      }
    }
    upward = !upward;
  }
}

function applyMaskCopy(
  base: boolean[][],
  isFunction: boolean[][],
  mask: number,
): boolean[][] {
  const size = base.length;
  const out: boolean[][] = Array.from({ length: size }, (_, r) =>
    Array.from({ length: size }, (_, c) =>
      isFunction[r][c] ? base[r][c] : base[r][c] !== maskMatches(mask, r, c),
    ),
  );
  drawFormatBitsOnGrid(out, isFunction, size, mask);
  out[size - 8][8] = true;
  return out;
}

function finderLikePenalty(line: readonly boolean[]): number {
  let score = 0;
  const n = line.length;
  for (let i = 0; i <= n - 11; i++) {
    // 10111010000
    const a =
      line[i] &&
      !line[i + 1] &&
      line[i + 2] &&
      line[i + 3] &&
      line[i + 4] &&
      !line[i + 5] &&
      line[i + 6] &&
      !line[i + 7] &&
      !line[i + 8] &&
      !line[i + 9] &&
      !line[i + 10];
    // 00001011101
    const b =
      !line[i] &&
      !line[i + 1] &&
      !line[i + 2] &&
      !line[i + 3] &&
      line[i + 4] &&
      !line[i + 5] &&
      line[i + 6] &&
      line[i + 7] &&
      line[i + 8] &&
      !line[i + 9] &&
      line[i + 10];
    if (a || b) score += 40;
  }
  return score;
}

function evaluatePenalty(grid: readonly (readonly boolean[])[]): number {
  const size = grid.length;
  let penalty = 0;

  // Rule 1 (adjacent runs >= 5) + Rule 3 (finder-like patterns)
  for (let r = 0; r < size; r++) {
    let runColor = grid[r][0];
    let runLen = 1;
    for (let c = 1; c < size; c++) {
      if (grid[r][c] === runColor) {
        runLen++;
      } else {
        if (runLen >= 5) penalty += 3 + (runLen - 5);
        runColor = grid[r][c];
        runLen = 1;
      }
    }
    if (runLen >= 5) penalty += 3 + (runLen - 5);
    penalty += finderLikePenalty(grid[r]);
  }

  const colBuf = new Array<boolean>(size);
  for (let c = 0; c < size; c++) {
    let runColor = grid[0][c];
    let runLen = 1;
    colBuf[0] = runColor;
    for (let r = 1; r < size; r++) {
      const cell = grid[r][c];
      colBuf[r] = cell;
      if (cell === runColor) {
        runLen++;
      } else {
        if (runLen >= 5) penalty += 3 + (runLen - 5);
        runColor = cell;
        runLen = 1;
      }
    }
    if (runLen >= 5) penalty += 3 + (runLen - 5);
    penalty += finderLikePenalty(colBuf);
  }

  // Rule 2 (2x2 same-color blocks)
  for (let r = 0; r < size - 1; r++) {
    for (let c = 0; c < size - 1; c++) {
      const cell = grid[r][c];
      if (cell === grid[r][c + 1] && cell === grid[r + 1][c] && cell === grid[r + 1][c + 1]) {
        penalty += 3;
      }
    }
  }

  // Rule 4 (dark/light balance)
  let darkCount = 0;
  for (let r = 0; r < size; r++) {
    for (let c = 0; c < size; c++) {
      if (grid[r][c]) darkCount++;
    }
  }
  const total = size * size;
  const k = Math.floor(Math.abs(darkCount * 20 - total * 10) / total);
  penalty += k * 10;

  return penalty;
}

/**
 * Encodes a UTF-8 string into an ISO/IEC 18004 QR Code matrix (Byte mode, EC Level M).
 */
export function encodeQrMatrix(text: string): QrMatrix {
  const payload = utf8Bytes(text);
  const spec = selectVersionSpec(payload.length);
  const dataCodewords = buildDataCodewords(payload, spec);
  const interleaved = buildInterleavedCodewords(dataCodewords, spec);
  const { modules: base, isFunction } = createFunctionGrid(spec);
  placeDataCodewords(base, isFunction, interleaved);

  let bestMask = 0;
  let bestPenalty = Number.POSITIVE_INFINITY;
  let bestGrid: boolean[][] = base;

  for (let mask = 0; mask < 8; mask++) {
    const candidate = applyMaskCopy(base, isFunction, mask);
    const penalty = evaluatePenalty(candidate);
    if (penalty < bestPenalty) {
      bestPenalty = penalty;
      bestMask = mask;
      bestGrid = candidate;
    }
  }

  return {
    version: spec.version,
    ecLevel: "M",
    mask: bestMask,
    size: bestGrid.length,
    quietZone: QR_QUIET_ZONE_MODULES,
    modules: bestGrid,
  };
}

/**
 * Builds a compact, integer-coordinate SVG path for all dark modules in a QR matrix,
 * offset by the matrix quiet zone so it renders crisply inside `viewBox="0 0 (size+2*qz) (size+2*qz)"`.
 */
export function qrMatrixToSvgPath(matrix: QrMatrix): string {
  const qz = matrix.quietZone;
  const segments: string[] = [];
  for (let r = 0; r < matrix.size; r++) {
    const row = matrix.modules[r];
    let c = 0;
    while (c < matrix.size) {
      if (!row[c]) {
        c++;
        continue;
      }
      const start = c;
      while (c < matrix.size && row[c]) c++;
      const runWidth = c - start;
      segments.push(`M${start + qz} ${r + qz}h${runWidth}v1h-${runWidth}z`);
    }
  }
  return segments.join("");
}
