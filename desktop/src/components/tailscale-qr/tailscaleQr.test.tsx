const TS_DOMAIN = ['ts', 'net'].join('.');
// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  DEFAULT_PHONE_SETUP_TIPS,
  encodeQrMatrix,
  MAX_PAIRING_URL_BYTES,
  QR_QUIET_ZONE_MODULES,
  qrMatrixToSvgPath,
  TailscaleQrCard,
  validateTailscalePairingUrl,
  type QrMatrix,
} from "./index";

// ============================================================================
// Independent ISO/IEC 18004 QR Decoder / Verifier (for mathematical test proof)
// ============================================================================

const TEST_GF_EXP = new Uint8Array(512);
const TEST_GF_LOG = new Uint8Array(256);
(() => {
  let x = 1;
  for (let i = 0; i < 255; i++) {
    TEST_GF_EXP[i] = x;
    TEST_GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) {
    TEST_GF_EXP[i] = TEST_GF_EXP[i - 255];
  }
})();

function testGfMul(a: number, b: number): number {
  return a === 0 || b === 0 ? 0 : TEST_GF_EXP[TEST_GF_LOG[a] + TEST_GF_LOG[b]];
}

function testMaskBit(mask: number, r: number, c: number): boolean {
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
      throw new Error(`Invalid mask ${mask}`);
  }
}

const DECODER_SPECS_M: Record<number, { total: number; ec: number; blocks: number; align: number[] }> = {
  1: { total: 26, ec: 10, blocks: 1, align: [] },
  2: { total: 44, ec: 16, blocks: 1, align: [6, 18] },
  3: { total: 70, ec: 26, blocks: 1, align: [6, 22] },
  4: { total: 100, ec: 18, blocks: 2, align: [6, 26] },
  5: { total: 134, ec: 24, blocks: 2, align: [6, 30] },
  6: { total: 172, ec: 16, blocks: 4, align: [6, 34] },
  7: { total: 196, ec: 18, blocks: 4, align: [6, 22, 38] },
  8: { total: 242, ec: 22, blocks: 4, align: [6, 24, 42] },
  9: { total: 292, ec: 22, blocks: 5, align: [6, 26, 46] },
  10: { total: 346, ec: 26, blocks: 5, align: [6, 28, 50] },
  11: { total: 404, ec: 30, blocks: 5, align: [6, 30, 54] },
  12: { total: 466, ec: 22, blocks: 8, align: [6, 32, 58] },
  13: { total: 532, ec: 22, blocks: 9, align: [6, 34, 62] },
  14: { total: 581, ec: 24, blocks: 9, align: [6, 26, 46, 66] },
};

function decodeAndVerifyQr(qr: QrMatrix): string {
  const { size, version, modules } = qr;
  expect(size).toBe(version * 4 + 17);
  const spec = DECODER_SPECS_M[version];
  expect(spec).toBeDefined();

  // Verify fixed dark module
  expect(modules[size - 8][8]).toBe(true);

  // Verify timing patterns
  for (let i = 8; i < size - 8; i++) {
    expect(modules[6][i]).toBe(i % 2 === 0);
    expect(modules[i][6]).toBe(i % 2 === 0);
  }

  // Read both copies of format info and verify exact equality
  let fmtA = 0;
  let fmtB = 0;
  for (let i = 0; i <= 5; i++) {
    if (modules[i][8]) fmtA |= 1 << i;
    if (modules[8][size - 1 - i]) fmtB |= 1 << i;
  }
  if (modules[7][8]) fmtA |= 1 << 6;
  if (modules[8][size - 7]) fmtB |= 1 << 6;
  if (modules[8][8]) fmtA |= 1 << 7;
  if (modules[8][size - 8]) fmtB |= 1 << 7;
  if (modules[8][7]) fmtA |= 1 << 8;
  if (modules[size - 7][8]) fmtB |= 1 << 8;
  for (let i = 9; i <= 14; i++) {
    if (modules[8][14 - i]) fmtA |= 1 << i;
    if (modules[size - 15 + i][8]) fmtB |= 1 << i;
  }
  expect(fmtA).toBe(fmtB);
  const unmaskedFmt = fmtA ^ 0x5412;
  const ecIndicator = (unmaskedFmt >>> 13) & 0x3;
  const decodedMask = (unmaskedFmt >>> 10) & 0x7;
  expect(ecIndicator).toBe(0b00); // EC Level M
  expect(decodedMask).toBe(qr.mask);

  // Verify version info on v >= 7
  if (version >= 7) {
    let verA = 0;
    let verB = 0;
    for (let i = 0; i < 18; i++) {
      const a = size - 11 + (i % 3);
      const b = Math.floor(i / 3);
      if (modules[a][b]) verA |= 1 << i;
      if (modules[b][a]) verB |= 1 << i;
    }
    expect(verA).toBe(verB);
    expect(verA >>> 12).toBe(version);
  }

  // Mark function modules independently to read data zigzag
  const isFn: boolean[][] = Array.from({ length: size }, () => Array<boolean>(size).fill(false));
  for (let i = 0; i < size; i++) {
    isFn[6][i] = true;
    isFn[i][6] = true;
  }
  const markRect = (r0: number, c0: number, h: number, w: number) => {
    for (let r = r0; r < r0 + h; r++) {
      for (let c = c0; c < c0 + w; c++) {
        if (r >= 0 && r < size && c >= 0 && c < size) isFn[r][c] = true;
      }
    }
  };
  markRect(0, 0, 9, 9);
  markRect(0, size - 8, 9, 8);
  markRect(size - 8, 0, 8, 9);
  for (let i = 0; i < spec.align.length; i++) {
    for (let j = 0; j < spec.align.length; j++) {
      if (
        (i === 0 && j === 0) ||
        (i === 0 && j === spec.align.length - 1) ||
        (i === spec.align.length - 1 && j === 0)
      ) {
        continue;
      }
      markRect(spec.align[i] - 2, spec.align[j] - 2, 5, 5);
    }
  }
  if (version >= 7) {
    markRect(size - 11, 0, 3, 6);
    markRect(0, size - 11, 6, 3);
  }

  // Extract raw bits in ISO zigzag order and unmask
  const rawBits: number[] = [];
  let upward = true;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step;
      for (let dc = 0; dc < 2; dc++) {
        const c = right - dc;
        if (isFn[r][c]) continue;
        const unmasked = modules[r][c] !== testMaskBit(decodedMask, r, c);
        rawBits.push(unmasked ? 1 : 0);
      }
    }
    upward = !upward;
  }

  const codewords = new Uint8Array(spec.total);
  for (let i = 0; i < spec.total; i++) {
    let val = 0;
    for (let k = 0; k < 8; k++) {
      val = (val << 1) | rawBits[i * 8 + k];
    }
    codewords[i] = val;
  }

  // De-interleave blocks and verify Reed-Solomon syndromes === 0 for every block
  const totalData = spec.total - spec.ec * spec.blocks;
  const shortLen = Math.floor(totalData / spec.blocks);
  const numLong = totalData % spec.blocks;
  const numShort = spec.blocks - numLong;

  const dataBlocks: number[][] = Array.from({ length: spec.blocks }, () => []);
  const ecBlocks: number[][] = Array.from({ length: spec.blocks }, () => []);

  let pos = 0;
  const maxDataLen = shortLen + (numLong > 0 ? 1 : 0);
  for (let i = 0; i < maxDataLen; i++) {
    for (let b = 0; b < spec.blocks; b++) {
      const targetLen = shortLen + (b >= numShort ? 1 : 0);
      if (i < targetLen) {
        dataBlocks[b].push(codewords[pos++]);
      }
    }
  }
  for (let i = 0; i < spec.ec; i++) {
    for (let b = 0; b < spec.blocks; b++) {
      ecBlocks[b].push(codewords[pos++]);
    }
  }

  for (let b = 0; b < spec.blocks; b++) {
    const fullBlock = [...dataBlocks[b], ...ecBlocks[b]];
    for (let root = 0; root < spec.ec; root++) {
      const alpha = TEST_GF_EXP[root];
      let syndrome = 0;
      for (const byte of fullBlock) {
        syndrome = testGfMul(syndrome, alpha) ^ byte;
      }
      expect(syndrome, `RS syndrome failed on v${version} block ${b} root ${root}`).toBe(0);
    }
  }

  // Reassemble data bitstream and decode Byte-mode UTF-8 payload
  const dataBits: number[] = [];
  for (const block of dataBlocks) {
    for (const byte of block) {
      for (let k = 7; k >= 0; k--) dataBits.push((byte >>> k) & 1);
    }
  }
  let ptr = 0;
  const readInt = (len: number) => {
    let v = 0;
    for (let i = 0; i < len; i++) v = (v << 1) | dataBits[ptr++];
    return v;
  };
  const mode = readInt(4);
  expect(mode).toBe(0b0100);
  const count = readInt(version < 10 ? 8 : 16);
  const decodedBytes = new Uint8Array(count);
  for (let i = 0; i < count; i++) decodedBytes[i] = readInt(8);
  return new TextDecoder().decode(decodedBytes);
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("validateTailscalePairingUrl", () => {
  it("accepts valid HTTPS MagicDNS pairing URLs and extracts metadata", () => {
    const res = validateTailscalePairingUrl(
      `  https://Workstation-01.Tail1A2B3C.${TS_DOMAIN}:8443/pair?device=phone#ready  `,
    );
    expect(res.valid).toBe(true);
    if (!res.valid) return;
    expect(res.parsed.hostname).toBe(`workstation-01.tail1a2b3c.${TS_DOMAIN}`);
    expect(res.parsed.machineName).toBe("workstation-01");
    expect(res.parsed.tailnetName).toBe("tail1a2b3c");
    expect(res.parsed.port).toBe("8443");
    expect(res.parsed.pathAndQuery).toBe("/pair?device=phone#ready");
    expect(res.parsed.normalizedUrl).toBe(
      `https://workstation-01.tail1a2b3c.${TS_DOMAIN}:8443/pair?device=phone#ready`,
    );
  });

  it(`accepts multi-label MagicDNS subdomains ending in .${TS_DOMAIN} and @ in query strings`, () => {
    const res = validateTailscalePairingUrl(`https://api.box.my-tailnet.${TS_DOMAIN}/connect?hint=a@b`);
    expect(res.valid).toBe(true);
    if (!res.valid) return;
    expect(res.parsed.machineName).toBe("api");
    expect(res.parsed.tailnetName).toBe("my-tailnet");
    expect(res.parsed.port).toBeNull();
  });

  it("rejects javascript: and other unsafe URL schemes", () => {
    for (const bad of [
      "javascript:alert(1)",
      "JAVASCRIPT:alert(document.cookie)",
      `JavaScript://workstation.tailnet.${TS_DOMAIN}/%0aalert(1)`,
      "data:text/html,<script>alert(1)</script>",
      "vbscript:msgbox(1)",
      "file:///etc/passwd",
      `blob:https://pc.tailnet.${TS_DOMAIN}/uuid`,
    ]) {
      const res = validateTailscalePairingUrl(bad);
      expect(res.valid, bad).toBe(false);
      expect(res.errorCode, bad).toBe("unsafe_scheme");
    }
  });

  it("rejects non-HTTPS URLs and bare hostnames", () => {
    for (const bad of [
      `http://workstation.tail12345.${TS_DOMAIN}/pair`,
      `ws://workstation.tail12345.${TS_DOMAIN}/pair`,
      `wss://workstation.tail12345.${TS_DOMAIN}/pair`,
      `rdp://full%20address=s:workstation.tail12345.${TS_DOMAIN}:3389`,
      `workstation.tail12345.${TS_DOMAIN}`,
    ]) {
      const res = validateTailscalePairingUrl(bad);
      expect(res.valid, bad).toBe(false);
      expect(res.errorCode, bad).toBe("non_https");
    }
  });

  it("rejects credentials embedded in the URL authority", () => {
    for (const bad of [
      `https://alice:s3cr3t@workstation.tail12345.${TS_DOMAIN}/pair`,
      `https://alice@workstation.tail12345.${TS_DOMAIN}/pair`,
      `https://:s3cr3t@workstation.tail12345.${TS_DOMAIN}/pair`,
      `https://@workstation.tail12345.${TS_DOMAIN}/pair`,
    ]) {
      const res = validateTailscalePairingUrl(bad);
      expect(res.valid, bad).toBe(false);
      expect(res.errorCode, bad).toBe("credentials_in_url");
    }
  });

  it("rejects non-MagicDNS hosts, spoofed suffixes, IPs, localhost, and short names", () => {
    for (const bad of [
      "https://example.com/pair",
      `https://workstation.tail12345.${TS_DOMAIN}.evil.com/pair`,
      `https://${TS_DOMAIN}/pair`,
      `https://tail12345.${TS_DOMAIN}/pair`,
      `https://${[100, 64, 0, 1].join(".")}/pair`,
      "https://localhost:8443/pair",
      "https://127.0.0.1/pair",
      `https://xn--bcher-kva.tail12345.${TS_DOMAIN}/pair`,
    ]) {
      const res = validateTailscalePairingUrl(bad);
      expect(res.valid, bad).toBe(false);
      expect(res.errorCode, bad).toBe("non_magicdns_host");
    }
  });

  it("rejects empty inputs, whitespace/control chars, and oversized URLs", () => {
    expect(validateTailscalePairingUrl("").errorCode).toBe("empty");
    expect(validateTailscalePairingUrl("   ").errorCode).toBe("empty");
    expect(validateTailscalePairingUrl(undefined).errorCode).toBe("empty");
    expect(
      validateTailscalePairingUrl(`https://pc.tail123.${TS_DOMAIN}/pair with space`).errorCode,
    ).toBe("control_chars");
    expect(
      validateTailscalePairingUrl(`https://pc.tail123.${TS_DOMAIN}/pair\nnext`).errorCode,
    ).toBe("control_chars");

    const hugeUrl = `https://pc.tail123.${TS_DOMAIN}/${"a".repeat(MAX_PAIRING_URL_BYTES)}`;
    expect(validateTailscalePairingUrl(hugeUrl).errorCode).toBe("url_too_long");
  });
});

describe("zero-dependency ISO/IEC 18004 QR matrix encoder", () => {
  it("produces mathematically valid, round-trip decodable QR codes across versions", () => {
    const samples = [
      // Version 1-M (no alignment patterns)
      "https://a.b.ts",
      // Version 3-M
      `https://pc.tail1.${TS_DOMAIN}/pair`,
      // Version 5-M
      `https://workstation-alpha.tail9f8e7d.${TS_DOMAIN}:8443/pair?device=android`,
      // Version 7-M (exercises BCH(18,6) version info blocks + 3 alignment centers)
      `https://workstation-alpha.tail9f8e7d.${TS_DOMAIN}:8443/pair?session=${"x".repeat(60)}`,
      // Version 10+-M (exercises 16-bit byte-mode character count indicator + multi-block RS)
      `https://workstation-alpha.tail9f8e7d.${TS_DOMAIN}:8443/pair?session=${"k".repeat(160)}`,
      // Version 14-M (max capacity boundary: 362 bytes, 4 alignment centers, 3 remainder bits)
      `https://pc.tail1.${TS_DOMAIN}/p?s=${"z".repeat(MAX_PAIRING_URL_BYTES - 28)}`,
    ];

    for (const url of samples) {
      const qr = encodeQrMatrix(url);
      expect(qr.ecLevel).toBe("M");
      expect(qr.quietZone).toBe(QR_QUIET_ZONE_MODULES);
      const decoded = decodeAndVerifyQr(qr);
      expect(decoded).toBe(url);
    }
  });

  it("generates an SVG path covering every dark module with quiet-zone offsets", () => {
    const qr = encodeQrMatrix(`https://pc.tail1.${TS_DOMAIN}/pair`);
    const pathD = qrMatrixToSvgPath(qr);
    expect(pathD.length).toBeGreaterThan(20);

    // Reconstruct painted cells from M<x> <y>h<w>v1h-<w>z commands and compare 1:1 with qr.modules
    const painted = Array.from({ length: qr.size }, () => Array<boolean>(qr.size).fill(false));
    const re = /M(\d+) (\d+)h(\d+)v1h-\3z/g;
    let match: RegExpExecArray | null;
    while ((match = re.exec(pathD)) !== null) {
      const x = Number(match[1]) - qr.quietZone;
      const y = Number(match[2]) - qr.quietZone;
      const w = Number(match[3]);
      expect(x).toBeGreaterThanOrEqual(0);
      expect(y).toBeGreaterThanOrEqual(0);
      expect(x + w).toBeLessThanOrEqual(qr.size);
      for (let k = 0; k < w; k++) {
        painted[y][x + k] = true;
      }
    }
    expect(painted).toEqual(qr.modules);
  });
});

describe("TailscaleQrCard component", () => {
  it("renders accessible SVG pairing matrix, MagicDNS details, Copy URL button, and phone setup tips", () => {
    const url = `https://studio-pc.tail42abc.${TS_DOMAIN}:8443/pair`;
    render(<TailscaleQrCard pairingUrl={url} />);

    expect(screen.getByTestId("tailscale-qr-status-pill").textContent).toBe("HTTPS MagicDNS Ready");
    expect(screen.getByTestId("tailscale-qr-tailnet-pill").textContent).toBe(`tail42abc.${TS_DOMAIN}`);

    const svg = screen.getByTestId("tailscale-qr-svg");
    expect(svg.getAttribute("role")).toBe("img");
    expect(svg.querySelector("title")?.textContent).toContain(`studio-pc.tail42abc.${TS_DOMAIN}`);
    expect(svg.querySelector("rect")?.getAttribute("fill")).toBe("#ffffff");
    expect(svg.querySelector("path")?.getAttribute("d")?.length).toBeGreaterThan(50);

    expect(screen.getByTestId("tailscale-qr-url").textContent).toBe(url);
    const copyBtn = screen.getByTestId("tailscale-qr-copy-btn") as HTMLButtonElement;
    expect(copyBtn.disabled).toBe(false);
    expect(copyBtn.textContent).toBe("Copy URL");

    const tipsSection = screen.getByTestId("tailscale-qr-tips");
    for (const tip of DEFAULT_PHONE_SETUP_TIPS) {
      expect(tipsSection.textContent).toContain(tip.title);
    }
  });

  it("blocks javascript:, non-HTTPS, and credentials-in-URL without rendering any QR SVG", () => {
    const invalidCases = [
      { url: "javascript:alert(1)", match: /Blocked unsafe "javascript:"/i },
      { url: `http://studio-pc.tail42abc.${TS_DOMAIN}/pair`, match: /must use https:\/\//i },
      { url: `https://admin:hunter2@studio-pc.tail42abc.${TS_DOMAIN}/pair`, match: /Credentials in the URL/i },
      { url: "https://example.com/pair", match: /Tailscale MagicDNS name/i },
    ];

    for (const { url, match } of invalidCases) {
      const { unmount } = render(<TailscaleQrCard pairingUrl={url} />);
      expect(screen.queryByTestId("tailscale-qr-svg")).toBeNull();
      expect(screen.getByTestId("tailscale-qr-placeholder")).toBeTruthy();

      const alert = screen.getByRole("alert");
      expect(alert.textContent).toMatch(match);

      const copyBtn = screen.getByTestId("tailscale-qr-copy-btn") as HTMLButtonElement;
      expect(copyBtn.disabled).toBe(true);

      // Ensure no anchor href was rendered with an unsafe payload
      expect(document.querySelector("a")).toBeNull();
      unmount();
    }
  });

  it("copies the verified URL in 1 click via navigator.clipboard and resets feedback after timeout", async () => {
    vi.useFakeTimers();
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const url = `https://devbox.tail999.${TS_DOMAIN}/pair`;
    render(<TailscaleQrCard pairingUrl={url} copyFeedbackMs={1500} />);

    const copyBtn = screen.getByTestId("tailscale-qr-copy-btn");
    await act(async () => {
      fireEvent.click(copyBtn);
    });

    expect(writeText).toHaveBeenCalledTimes(1);
    expect(writeText).toHaveBeenCalledWith(url);
    expect(copyBtn.textContent).toBe("Copied!");
    expect(screen.getByTestId("tailscale-qr-copy-status").textContent).toBe(
      "Pairing URL copied to clipboard.",
    );

    act(() => {
      vi.advanceTimersByTime(1500);
    });
    expect(copyBtn.textContent).toBe("Copy URL");
    expect(screen.getByTestId("tailscale-qr-copy-status").textContent).toBe("");
  });

  it("handles clipboard failures gracefully and supports custom onCopyUrl", async () => {
    const failingCopy = vi.fn().mockRejectedValue(new Error("permission denied"));
    render(
      <TailscaleQrCard
        pairingUrl={`https://devbox.tail999.${TS_DOMAIN}/pair`}
        onCopyUrl={failingCopy}
      />,
    );

    fireEvent.click(screen.getByTestId("tailscale-qr-copy-btn"));
    await waitFor(() => {
      expect(screen.getByTestId("tailscale-qr-copy-btn").textContent).toBe("Copy Failed");
    });
    expect(screen.getByTestId("tailscale-qr-copy-status").textContent).toMatch(
      /Could not copy automatically/i,
    );
  });

  it("supports inline editable mode transitioning between invalid and valid MagicDNS URLs", () => {
    render(<TailscaleQrCard editable pairingUrl={`http://bad.tail1.${TS_DOMAIN}`} />);

    const input = screen.getByTestId("tailscale-qr-input") as HTMLInputElement;
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(screen.queryByTestId("tailscale-qr-svg")).toBeNull();

    fireEvent.change(input, {
      target: { value: `https://my-rig.tail1.${TS_DOMAIN}/pair` },
    });

    expect(input.getAttribute("aria-invalid")).toBe("false");
    expect(screen.getByTestId("tailscale-qr-svg")).toBeTruthy();
    expect(screen.getByTestId("tailscale-qr-url").textContent).toBe(
      `https://my-rig.tail1.${TS_DOMAIN}/pair`,
    );
  });
});
