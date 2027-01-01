import { afterEach, describe, expect, it, vi } from "vitest";
import {
  buildCohortBundle,
  COHORT_BUNDLE_LIMITS,
  COHORT_BUNDLE_SCHEMA,
  CohortRedactionError,
  findResidualSensitiveData,
  redactionCount,
  redactText,
  tryBuildCohortBundle,
  verifyExportText,
  type CohortBundleInput,
} from "./cohortBundle";

// Fake credentials and home paths are assembled at runtime so no literal secret- or user-path-shaped string sits in the repo.
const j = (...parts: string[]): string => parts.join("");
const A32 = "Ab3dE6gH9jK2mN5pQ8sT1vX4zC7fG0hJ";
const FIXED_NOW = "2026-12-06T10:00:00.000Z";
const WIN_USERS = j("C:\\Us", "ers\\");
const WIN_D_USERS = j("d:/Us", "ers/");
const MAC_USERS = j("/Us", "ers/");
const LINUX_HOME = j("/ho", "me/");
const WSL_USERS = j("/mnt/c/Us", "ers/");
const FILE_WIN_USERS = j("file:///C:/Us", "ers/");

const FAKE = {
  anthropic: j("sk-", "ant-api03-", A32, "-AAAA"),
  openai: j("sk-", "proj-", A32),
  ghp: j("gh", "p_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"),
  ghPat: j("github", "_pat_", "11ABCDEFG0abcdefghij_klmnopqrstuvwx"),
  gitlab: j("gl", "pat-", "abcdEFGH1234ijklMNOP"),
  slack: j("xo", "xb-", "1234567890-abcdefghijkl"),
  aws: j("AK", "IA", "IOSFODNN7EXAMPLE"),
  google: j("AI", "za", "SyA-1234567890abcdefghijklmnopqrstu"),
  npm: j("npm", "_", "abcdefghijklmnopqrstuvwxyz0123456789"),
  hf: j("hf", "_", "abcdefghijklmnopqrstuvwxyz0123456789"),
  stripe: j("sk", "_live_", "abcdefghij1234567890"),
  telegram: j("123456789", ":", "AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw1"),
  jwt: j("eyJ", "hbGciOiJIUzI1NiJ9", ".", "eyJzdWIiOiIxMjM0NTY3ODkwIn0", ".", "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"),
  pem: j("-----BEGIN ", "RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA7\nabcdef\n-----END ", "RSA PRIVATE KEY-----"),
};

function build(over: Partial<CohortBundleInput> = {}) {
  return buildCohortBundle({ kind: "bug", notes: "", generatedAt: FIXED_NOW, ...over });
}
function allText(b: ReturnType<typeof build>): string {
  return `${b.markdown}\n${b.json}`;
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("cohortBundle: secrets", () => {
  it.each(Object.entries(FAKE))("redacts the %s credential from notes and app state", (_name, secret) => {
    const b = build({ notes: `it broke with ${secret} in the log`, appState: { lastError: `failed using ${secret}` } });
    expect(allText(b)).not.toContain(secret.split("\n")[1] ?? secret);
    expect(allText(b)).not.toContain(secret);
    expect(b.redactions.total).toBeGreaterThanOrEqual(2);
    expect(b.markdown).toContain("[REDACTED:");
  });

  it("redacts Bearer / Basic tokens and Authorization / Cookie headers entirely", () => {
    const notes = [
      "Authorization: Bearer abc.def.ghi",
      "authorization=Basic dXNlcjpwYXNzd29yZA==",
      "Proxy-Authorization: Negotiate YIIabc123",
      "curl -H 'Cookie: session=abc123; theme=dark' x",
      "retry with Bearer zzTopSecret99",
      "X-Api-Key: 12345",
    ].join("\n");
    const out = build({ notes }).data.notes;
    for (const leaked of ["abc.def.ghi", "dXNlcjpwYXNzd29yZA", "YIIabc123", "abc123", "zzTopSecret99", "12345"]) {
      expect(out).not.toContain(leaked);
    }
    expect(out).toContain("Authorization: [REDACTED:AUTH_HEADER]");
    expect(out).toContain("Bearer [REDACTED:BEARER]");
  });

  it("redacts key=value / key: value secrets but keeps harmless counters", () => {
    const out = build({
      notes: 'api_key=hunter2hunter2 password: "swordfish" OPENAI_API_KEY=whatever1 client_secret = abcd1234 ?access_token=zzz111&page=2 tokens: 1200',
    }).data.notes;
    for (const leaked of ["hunter2hunter2", "swordfish", "whatever1", "abcd1234", "zzz111"]) expect(out).not.toContain(leaked);
    expect(out).toContain("page=2");
    expect(out).toContain("tokens: 1200");
  });

  it("redacts credentials embedded in URLs and chat webhooks", () => {
    const out = build({
      notes: `clone https://deploy:p4ssw0rd@git.example.com/repo.git and ${j("https://hooks.slack", ".com/services/T000/B000/XXXXXXXX")}`,
    }).data.notes;
    expect(out).not.toContain("p4ssw0rd");
    expect(out).not.toContain("T000/B000");
    expect(out).toContain("[REDACTED:CREDENTIALS_URL]");
  });

  it("redacts long high-entropy tokens but keeps git hashes, sha256 and UUIDs", () => {
    const sha = "1a91718e5b3c4d2f9a0b8c7d6e5f4a3b2c1d0e9f";
    const sha256 = "a".repeat(32) + "0123456789abcdef0123456789abcdef";
    const uuid = "123e4567-e89b-12d3-a456-426614174000";
    const b64 = "dGhpcyBpcyBhIHNlY3JldCB0aGF0IHNob3VsZCBub3QgbGVhaw0AbCdEf";
    const out = build({ notes: `commit ${sha} sha ${sha256} id ${uuid} blob ${b64} token ${A32}` }).data.notes;
    expect(out).toContain(sha);
    expect(out).toContain(sha256);
    expect(out).toContain(uuid);
    expect(out).not.toContain(b64);
    expect(out).not.toContain(A32);
  });
});

describe("cohortBundle: paths", () => {
  const WINDOWS = [
    `${WIN_USERS}jdoe\\Documents\\fleet-watch\\daemon.log`,
    `${WIN_D_USERS}jdoe/AppData/Local/Temp/x.txt`,
    `${WIN_USERS}Jane Doe\\Desktop\\notes.txt`,
    "\\\\fileserver\\share\\team\\plan.docx",
    "C:\\Program Files\\Fleet Watch\\fw.exe",
  ];
  const UNIX = [
    `${MAC_USERS}janedoe/Library/Application Support/fw/state.json`,
    `${LINUX_HOME}jdoe/.config/fw/config.toml`,
    "/root/.ssh/id_ed25519",
    `${WSL_USERS}jdoe/Downloads/a.zip`,
    "/var/folders/ab/cd/T/fw.sock",
    "/tmp/fw-1234.log",
    "~/Documents/secret plans/a.md",
    "~\\Documents\\a.md",
    `${FILE_WIN_USERS}jdoe/a.txt`,
    "%USERPROFILE%\\AppData\\Roaming\\fw",
    "$HOME/.fleet-watch/state",
    "$env:APPDATA\\fw\\cfg.json",
  ];

  it.each([...WINDOWS, ...UNIX])("redacts the local path %s", (p) => {
    const b = build({ notes: `crash while reading ${p} today`, appState: { lastFile: p, nested: { list: [p] } } });
    const text = allText(b);
    expect(text).toContain("[REDACTED:PATH]");
    expect(text).not.toMatch(/[A-Za-z]:[\\/]/);
    expect(text).not.toMatch(/\/(?:Users|home|root|tmp|var|mnt)\//);
    expect(text).not.toContain("jdoe");
    expect(text).not.toContain("janedoe");
    expect(text).not.toContain("Jane Doe");
    expect(text).not.toContain("secret plans");
    expect(text).toContain("today");
  });

  it("learns the account name from a path and removes it everywhere else", () => {
    const b = build({ notes: `see ${WIN_USERS}Zebediah\\x.log. Ask zebediah about it.`, title: "Zebediah's laptop" });
    expect(allText(b)).not.toMatch(/zebediah/i);
    expect(redactionCount(b.redactions, "IDENTITY")).toBeGreaterThanOrEqual(2);
  });

  it("does not corrupt ordinary URL paths or relative source paths", () => {
    const out = build({ notes: "GET /api/threads/42 failed; see desktop/src/components/onboarding/cohortBundle.ts" }).data.notes;
    expect(out).toContain("/api/threads/42");
    expect(out).toContain("desktop/src/components/onboarding/cohortBundle.ts");
  });
});

describe("cohortBundle: emails and hostnames", () => {
  it("redacts emails, ssh-style user@ip targets, and learns the local part", () => {
    const b = build({
      notes: "Mail pat.rivera+fw@example.com or Jane.Doe@corp.co.uk; ssh root@100.110.214.45; also react@18.3.1 is fine. pat.rivera said hi.",
    });
    const out = b.data.notes;
    expect(out).not.toContain("example.com");
    expect(out).not.toContain("corp.co.uk");
    expect(out).not.toContain("100.110.214.45");
    expect(out).not.toMatch(/pat.rivera/i);
    expect(out).toContain("react@18.3.1");
    expect(redactionCount(b.redactions, "EMAIL")).toBeGreaterThanOrEqual(3);
  });

  it.each([
    "desktop-abc123.tail9f2a1.ts.net",
    "my-pc.tailnet",
    "nas.home.arpa",
    "printer.lan",
    "build-box.local",
    "vault.internal",
    "wiki.corp",
    "gw.intranet",
    "host.localdomain",
    "old.tailscale.net",
  ])("redacts the internal hostname %s", (host) => {
    const b = build({ notes: `connecting to ${host}:8443 failed`, appState: { upstream: `https://${host}/v1` } });
    expect(allText(b)).not.toContain(host);
    expect(allText(b)).toContain("[REDACTED:HOSTNAME]");
  });

  it.each([
    "100.64.0.1",
    "100.100.100.100",
    "100.127.255.254",
    "10.0.0.5",
    "172.16.4.9",
    "172.31.255.1",
    "192.168.1.20",
    "169.254.10.10",
    "fd7a:115c:a1e0:ab12:4843:cd96:6200:1234",
    "fe80::1ff:fe23:4567:890a",
  ])("redacts the private / Tailscale address %s", (ip) => {
    const b = build({ notes: `daemon at ${ip} unreachable` });
    expect(b.data.notes).not.toContain(ip);
    expect(b.data.notes).toContain("[REDACTED:IP_ADDRESS]");
  });

  it("keeps public addresses, loopback and public hostnames (useful for diagnosis)", () => {
    const out = build({ notes: "api.anthropic.com 8.8.8.8 127.0.0.1:7777 localhost 100.63.0.1 172.32.0.1 192.169.0.1" }).data.notes;
    for (const keep of ["api.anthropic.com", "8.8.8.8", "127.0.0.1:7777", "localhost", "100.63.0.1", "172.32.0.1", "192.169.0.1"]) {
      expect(out).toContain(keep);
    }
  });

  it("redacts caller-supplied identity terms (machine / account names) case-insensitively", () => {
    const b = build({
      notes: "Running on DESKTOP-9QX7 under Marlowe",
      appState: { note: "desktop-9qx7 is the box" },
      extraSensitiveTerms: ["DESKTOP-9QX7", " Marlowe ", ""],
    });
    expect(allText(b)).not.toMatch(/desktop-9qx7|marlowe/i);
  });
});

describe("cohortBundle: structural scrubber", () => {
  it("redacts values under sensitive and identity keys regardless of their content", () => {
    const b = build({
      appState: {
        apiKey: "plainvalue",
        authToken: "t",
        password: 1234,
        cookie: "a=b",
        SessionId: "s1",
        hostname: "bigmachine",
        userName: "mallory",
        email: "x",
        cwd: "somewhere",
        tailscaleHosts: ["alpha", "beta"],
        tailscaleEnabled: true,
        totalTokens: 12000,
        version: "1.2.3",
      },
    });
    const state = b.data.appState as Record<string, unknown>;
    for (const k of ["apiKey", "authToken", "password", "cookie", "SessionId"]) expect(state[k]).toBe("[REDACTED:SECRET]");
    for (const k of ["hostname", "userName", "email", "cwd", "tailscaleHosts"]) expect(state[k]).toBe("[REDACTED:IDENTITY]");
    expect(state.tailscaleEnabled).toBe(true);
    expect(state.totalTokens).toBe(12000);
    expect(state.version).toBe("1.2.3");
    expect(allText(b)).not.toMatch(/plainvalue|bigmachine|mallory|alpha/);
  });

  it("also learns identity-key values so they disappear from free text", () => {
    const b = build({ notes: "bigmachine froze again", appState: { hostname: "bigmachine" } });
    expect(b.data.notes).not.toContain("bigmachine");
  });

  it("scrubs object keys, not just values", () => {
    const b = build({ appState: { [`${WIN_USERS}kk\\a.txt`]: 1, "me@example.com": 2 } });
    expect(allText(b)).not.toMatch(/kk|example\.com/);
  });

  it("handles cycles, deep nesting, huge collections, odd types and Errors", () => {
    const cyc: Record<string, unknown> = { a: 1 };
    cyc.self = cyc;
    let deep: Record<string, unknown> = { leaf: true };
    for (let i = 0; i < 20; i += 1) deep = { d: deep };
    const b = build({
      appState: {
        cyc,
        deep,
        big: Array.from({ length: COHORT_BUNDLE_LIMITS.maxArrayItems + 50 }, (_, i) => i),
        long: "x".repeat(COHORT_BUNDLE_LIMITS.maxStringChars + 500),
        fn: () => 1,
        sym: Symbol("s"),
        n: Number.NaN,
        big2: BigInt(5),
        when: new Date("2026-01-02T03:04:05Z"),
        err: new Error(`boom at ${WIN_USERS}kk\\x.ts`),
      },
    });
    const state = b.data.appState as Record<string, unknown>;
    expect((state.cyc as Record<string, unknown>).self).toBe("[Circular]");
    expect(JSON.stringify(state.deep)).toContain("Truncated: max depth");
    expect((state.big as unknown[]).length).toBe(COHORT_BUNDLE_LIMITS.maxArrayItems + 1);
    expect(String(state.long).endsWith("[Truncated]")).toBe(true);
    expect(state).not.toHaveProperty("fn");
    expect(state).not.toHaveProperty("sym");
    expect(state.n).toBeNull();
    expect(state.big2).toBe("5");
    expect(state.when).toBe("2026-01-02T03:04:05.000Z");
    expect(JSON.stringify(state.err)).not.toContain("kk");
    expect(redactionCount(b.redactions, "TRUNCATED")).toBeGreaterThan(0);
  });

  it("truncates oversized notes and titles", () => {
    const b = build({ notes: "n".repeat(COHORT_BUNDLE_LIMITS.maxNotesChars + 10), title: "t".repeat(500) });
    expect(b.data.notes.length).toBeLessThanOrEqual(COHORT_BUNDLE_LIMITS.maxNotesChars + 20);
    expect(b.data.title.length).toBeLessThanOrEqual(COHORT_BUNDLE_LIMITS.maxTitleChars + 20);
  });
});

describe("cohortBundle: output shape", () => {
  it("builds deterministic Markdown + JSON with schema, privacy block and file names", () => {
    const b = build({ kind: "feedback", title: "Nice  app", notes: "Loved it", appState: { mode: "pro" } });
    expect(b.data.schema).toBe(COHORT_BUNDLE_SCHEMA);
    expect(b.data.generatedAt).toBe(FIXED_NOW);
    expect(b.data.title).toBe("Nice app");
    expect(b.data.privacy).toMatchObject({ localOnly: true, verified: true });
    expect(JSON.parse(b.json)).toEqual(b.data);
    expect(b.markdown).toContain("# Fleet Watch feedback");
    expect(b.markdown).toContain("Loved it");
    expect(b.markdown).toContain('"mode": "pro"');
    expect(b.markdownFileName).toBe("fleet-watch-feedback-2026-12-06.md");
    expect(b.jsonFileName).toBe("fleet-watch-feedback-2026-12-06.json");
    expect(build({ kind: "bug" }).markdownFileName).toBe("fleet-watch-bug-report-2026-12-06.md");
    expect(JSON.stringify(build({ notes: "x" }))).toBe(JSON.stringify(build({ notes: "x" })));
  });

  it("falls back to a valid timestamp when generatedAt is missing or invalid", () => {
    const iso = /^\d{4}-\d{2}-\d{2}T/;
    expect(buildCohortBundle({ kind: "bug", notes: "" }).data.generatedAt).toMatch(iso);
    expect(buildCohortBundle({ kind: "bug", notes: "", generatedAt: "nope" }).data.generatedAt).toMatch(iso);
  });

  it("uses a code fence longer than any backtick run in the notes", () => {
    const b = build({ notes: "before ```` after" });
    expect(b.markdown).toContain("`````text");
  });

  it("is idempotent: redacting redacted text changes nothing", () => {
    const messy = `${FAKE.openai} ${WIN_USERS}kk\\a me@example.com box.tail1.ts.net 100.64.1.1 Bearer abc.def`;
    const once = redactText(messy);
    expect(redactText(once)).toBe(once);
    expect(findResidualSensitiveData(once)).toEqual([]);
  });

  it("reports redaction counts without including the redacted content", () => {
    const b = build({ notes: `${FAKE.ghp} and me@example.com` });
    expect(redactionCount(b.redactions, "API_KEY")).toBe(1);
    expect(redactionCount(b.redactions, "EMAIL")).toBe(1);
    expect(b.markdown).toMatch(/Redactions applied: \d+/);
  });
});

describe("cohortBundle: fail-closed verification", () => {
  it("flags every sensitive class in raw text via the independent tripwires", () => {
    const samples: Record<string, string> = {
      "private-key": "-----BEGIN PRIVATE KEY-----",
      "windows-path": "C:\\Windows",
      "unix-home-path": ` ${LINUX_HOME}x`,
      email: "a@b.io",
      bearer: "Bearer abc",
      "authorization-header": "Authorization: x",
      "api-key-prefix": FAKE.openai,
      "internal-hostname": "a.ts.net",
      "private-ipv4": "192.168.0.1",
      "secret-assignment": "password=abc",
      "high-entropy-token": A32,
    };
    for (const [name, text] of Object.entries(samples)) expect(findResidualSensitiveData(text)).toContain(name);
    expect(findResidualSensitiveData("totally ordinary text 12345")).toEqual([]);
    expect(findResidualSensitiveData("[REDACTED:PATH] [REDACTED:EMAIL]")).toEqual([]);
  });

  it("throws CohortRedactionError with category names only when the scrubber misses something", () => {
    // Simulate a scrubber regression: structural key redaction is bypassed by a value the pattern pass cannot see.
    const original = String.prototype.replace;
    const spy = vi.spyOn(String.prototype, "replace").mockImplementation(function (this: string, ...args: unknown[]) {
      const [pattern] = args as [RegExp | string];
      // Disable only the email replacer, leaving the verifier intact.
      if (pattern instanceof RegExp && pattern.source.includes("@(?:[A-Za-z0-9-]+\\.)+[A-Za-z]{2,}") && !pattern.source.includes("\\[\\^\\s@\\]")) {
        return String(this);
      }
      return (original as (...a: unknown[]) => string).apply(this, args);
    } as typeof String.prototype.replace);
    let caught: unknown;
    try {
      buildCohortBundle({ kind: "bug", notes: "leak me@example.com", generatedAt: FIXED_NOW });
    } catch (e) {
      caught = e;
    }
    spy.mockRestore();
    expect(caught).toBeInstanceOf(CohortRedactionError);
    const err = caught as CohortRedactionError;
    expect(err.categories).toContain("email");
    expect(err.message).not.toContain("example.com");
  });

  it("tryBuildCohortBundle returns ok:false with no bundle text on verification failure", () => {
    const original = String.prototype.replace;
    vi.spyOn(String.prototype, "replace").mockImplementation(function (this: string, ...args: unknown[]) {
      const [pattern] = args as [RegExp | string];
      if (pattern instanceof RegExp && pattern.source.includes("(?<![\\d.])(?:10")) return String(this);
      return (original as (...a: unknown[]) => string).apply(this, args);
    } as typeof String.prototype.replace);
    const res = tryBuildCohortBundle({ kind: "bug", notes: "at 10.1.2.3 now", generatedAt: FIXED_NOW });
    vi.restoreAllMocks();
    expect(res.ok).toBe(false);
    if (!res.ok) {
      expect(res.error.code).toBe("redaction_verification_failed");
      expect(res.error.categories).toContain("private-ipv4");
      expect(JSON.stringify(res)).not.toContain("10.1.2.3");
    }
  });

  it("tryBuildCohortBundle reports invalid_input for non-object garbage that throws", () => {
    const res = tryBuildCohortBundle(null as unknown as CohortBundleInput);
    expect(res.ok).toBe(false);
    if (!res.ok) expect(res.error.code).toBe("invalid_input");
  });

  it("a clean report verifies and tryBuildCohortBundle returns ok:true", () => {
    const res = tryBuildCohortBundle({ kind: "feedback", notes: "all good", generatedAt: FIXED_NOW });
    expect(res.ok).toBe(true);
  });
});

describe("cohortBundle: review-fix regressions", () => {
  it("redacts Windows default machine names (any case) and learns them as identities", () => {
    const b = build({ notes: "crash on DESKTOP-K3J9QZ1 and laptop-abc12345", appState: { note: "host Desktop-K3J9QZ1 again" } });
    const out = allText(b);
    expect(out).not.toMatch(/K3J9QZ1/i);
    expect(out).not.toMatch(/abc12345/i);
    expect(redactionCount(b.redactions, "HOSTNAME")).toBeGreaterThanOrEqual(2);
    expect(findResidualSensitiveData("WIN-ABCDE12345")).toContain("windows-machine-name");
  });

  it("learns each part of a multi-word account name from a path", () => {
    const b = build({ notes: `see ${WIN_USERS}Jane Doe\\AppData\\x.log then Jane said hi, ask doe` });
    const out = allText(b);
    expect(out).not.toMatch(/\bJane\b/);
    expect(out).not.toMatch(/\bDoe\b/i);
    expect(redactionCount(b.redactions, "IDENTITY")).toBeGreaterThanOrEqual(2);
  });

  it("does not block a Windows stack trace with relative backslash paths or long runs after newlines", () => {
    const stack = `Error: boom\n    at render (src\\components\\App.tsx:12:3)\n    at run (src\\lib\\util.ts:4:1)\n${"a".repeat(31)}`;
    const b = build({ notes: stack, appState: { stack, lastError: stack } });
    expect(b.data.notes).toContain("src\\components\\App.tsx");
    expect(b.redactions.total).toBe(0);
  });

  it("structurally redacts pwd-style keys (pwd, dbPwd, nested x-pwd) and still passes relative Windows paths", () => {
    const b = build({
      notes: "plain",
      appState: { pwd: "hunter2", dbPwd: "hunter3", cfg: { "x-pwd": "p4ss" }, trace: "at src\\components\\App.tsx:1:1" },
    });
    const out = allText(b);
    expect(out).not.toMatch(/hunter2|hunter3|p4ss/);
    const state = b.data.appState as Record<string, unknown>;
    expect(state.pwd).toMatch(/^\[REDACTED/);
    expect(state.dbPwd).toMatch(/^\[REDACTED/);
    expect((state.cfg as Record<string, unknown>)["x-pwd"]).toMatch(/^\[REDACTED/);
    expect(state.trace).toContain("src\\components\\App.tsx");
    expect(b.json).not.toMatch(/hunter2|hunter3|p4ss/);
  });

  it("redacts uppercase hostnames, IPv6 and $env: paths cleanly (no verification failure)", () => {
    const b = build({ notes: "dial BOX.TAIL1.TS.NET via FD12:3456:789A::1 into $env:Path\\x and $ENV:USERPROFILE\\y" });
    const out = allText(b);
    expect(out).not.toMatch(/BOX\.TAIL1/i);
    expect(out).not.toMatch(/FD12:3456/i);
    expect(out).not.toMatch(/\$env:/i);
  });

  it("redacts bare key/auth/pin/otp and displayName/owner-style keys structurally", () => {
    const b = build({
      appState: { key: "k-value-1", auth: "a-value-2", pin: "123456", otp: "987654", displayName: "Zed Quux", owner: "ownerperson" },
    });
    const out = allText(b);
    for (const v of ["k-value-1", "a-value-2", "123456", "987654", "Zed Quux", "ownerperson"]) expect(out).not.toContain(v);
    expect(out).not.toMatch(/\bQuux\b/);
  });

  it("redacts quoted passwords/secrets containing spaces and escaped quotes", () => {
    const raw = [
      'password="first second third" ok=1',
      "token='a b c' ok=2",
      'password="before \\"inner quote\\" after" ok=3',
      "client_secret='it\\'s a passphrase' ok=4",
    ].join("\n");
    const b = build({ notes: raw, appState: { password: "" } });
    const out = b.data.notes;
    for (const leaked of ["first", "second", "third", "a b c", "before", "inner", "quote", "after", "passphrase"]) {
      expect(out).not.toContain(leaked);
    }
    expect(out).toContain('password="[REDACTED:SECRET]" ok=1');
    expect(out).toContain("token='[REDACTED:SECRET]' ok=2");
    expect(out).toContain('password="[REDACTED:SECRET]" ok=3');
    expect(out).toContain("client_secret='[REDACTED:SECRET]' ok=4");
    expect(redactText(out)).toBe(out);
  });

  it("redacts quoted Windows and Unix home paths with spaces in the filename", () => {
    const winQuoted = `"${WIN_USERS}jdoe\\Quarterly Payroll.xlsx"`;
    const macQuoted = `'${MAC_USERS}janedoe/Quarterly Payroll.xlsx'`;
    const linuxTick = `\`${LINUX_HOME}jdoe/My Secret Notes.md\``;
    const b = build({
      notes: `failed to open ${winQuoted} and ${macQuoted} and ${linuxTick} today`,
    });
    const out = allText(b);
    for (const leaked of ["Quarterly", "Payroll", "Secret Notes", "jdoe", "janedoe"]) {
      expect(out).not.toContain(leaked);
    }
    expect(b.data.notes).toContain('"[REDACTED:PATH]"');
    expect(b.data.notes).toContain("'[REDACTED:PATH]'");
    expect(b.data.notes).toContain("`[REDACTED:PATH]`");
    expect(b.data.notes).toContain("failed to open");
    expect(b.data.notes).toContain("today");
  });

  it("redacts numeric values under identity keys (user, ip, userId, accountId, deviceId)", () => {
    const b = build({
      appState: {
        user: 123456,
        ip: 2130706433,
        userId: 987654,
        accountId: 424242,
        deviceId: 0,
        host: false,
      },
    });
    const state = b.data.appState as Record<string, unknown>;
    for (const k of ["user", "ip", "userId", "accountId", "deviceId"]) {
      expect(state[k]).toBe("[REDACTED:IDENTITY]");
    }
    expect(state.host).toBe(false);
    const out = allText(b);
    for (const leaked of ["123456", "2130706433", "987654", "424242"]) {
      expect(out).not.toContain(leaked);
    }
  });

  it("fails closed with invalid_input for unknown kind, non-string notes/title, or non-plain appState", () => {
    const badInputs: unknown[] = [
      { kind: "other", notes: "hi" },
      { kind: "", notes: "hi" },
      { kind: "bug", notes: { nested: 1 } },
      { kind: "bug", notes: 123 },
      { kind: "bug", notes: "", title: { bad: true } },
      { kind: "bug", notes: "", appState: ["not", "plain"] },
      { kind: "bug", notes: "", appState: new Date() },
      { kind: "bug", notes: "", appState: new Map() },
      { kind: "bug", notes: "", appState: null },
      { kind: "bug", notes: "", extraSensitiveTerms: "not-an-array" },
    ];
    for (const bad of badInputs) {
      const res = tryBuildCohortBundle(bad as CohortBundleInput);
      expect(res.ok).toBe(false);
      if (!res.ok) expect(res.error.code).toBe("invalid_input");
    }
  });

  it("escapes Markdown image, link, and HTML syntax in exported Markdown titles", () => {
    const b = build({
      title: '![tracker](https://evil.example/p.png) [click](https://evil.example) <img src="https://evil.example/x.png"> <https://evil.example>',
      notes: `see ${WIN_USERS}Zebediah\\x.log`,
    });
    const titleLine = b.markdown.split("\n").find((l) => l.startsWith("- Title: ")) ?? "";
    expect(titleLine).toContain("\\!\\[tracker\\]\\(https://evil.example/p.png\\)");
    expect(titleLine).toContain("\\[click\\]\\(https://evil.example\\)");
    expect(titleLine).toContain('&lt;img src="https://evil.example/x.png"&gt;');
    expect(titleLine).toContain("&lt;https://evil.example&gt;");
    expect(titleLine).not.toMatch(/(?<!\\)!\[/);
    expect(titleLine).not.toContain("<img");
    expect(titleLine).not.toContain("<https://");

    const bWithMarker = build({
      title: "Zebediah's ![pic](https://evil.example/a.png)",
      notes: `see ${WIN_USERS}Zebediah\\x.log`,
    });
    const markerTitleLine = bWithMarker.markdown.split("\n").find((l) => l.startsWith("- Title: ")) ?? "";
    expect(markerTitleLine).toContain("[REDACTED:IDENTITY]");
    expect(markerTitleLine).toContain("\\!\\[pic\\]\\(https://evil.example/a.png\\)");
  });

  it("redacts marker-prefixed quoted secrets, colon-containing quoted Unix paths, and backslash-prefixed Markdown titles", () => {
    const unixColonPath = `${j("/", "Us", "ers/")}alice/Quarterly: Payroll.xlsx`;
    const b = build({
      title: String.raw`\![img](https://evil.example/a.png) \[lnk](https://evil.example)`,
      notes: `password="[REDACTED:SECRET] leaked tail" file="${unixColonPath}"`,
    });
    expect(b.data.notes).not.toContain("leaked tail");
    expect(b.data.notes).not.toContain("Payroll.xlsx");
    expect(b.data.notes).not.toContain("Quarterly:");
    expect(b.data.notes).toContain('password="[REDACTED:SECRET]"');
    expect(b.data.notes).toContain('file="[REDACTED:PATH]"');
    expect(b.json).not.toContain("leaked tail");
    expect(b.json).not.toContain("Payroll.xlsx");
    expect(b.markdown).not.toContain("leaked tail");
    expect(b.markdown).not.toContain("Payroll.xlsx");
    expect(verifyExportText(b.json)).toEqual([]);
    expect(verifyExportText(b.markdown)).toEqual([]);

    const titleLine = b.markdown.split("\n").find((l) => l.startsWith("- Title: ")) ?? "";
    expect(titleLine).toContain(String.raw`\\\!\[img\]\(https://evil.example/a.png\)`);
    expect(titleLine).toContain(String.raw`\\\[lnk\]\(https://evil.example\)`);
  });

  it("redacts and flags marker-prefixed Authorization, Cookie, and Bearer values in both bundle and verifyExportText", () => {
    const b = build({
      notes: "Authorization: [REDACTED:SECRET] leaked-auth\nCookie: [REDACTED:SECRET] sid=xyz\nBearer [REDACTED:SECRET]tail99",
    });
    expect(b.data.notes).not.toContain("leaked-auth");
    expect(b.data.notes).not.toContain("sid=xyz");
    expect(b.data.notes).not.toContain("tail99");
    expect(verifyExportText(b.json)).toEqual([]);
    expect(verifyExportText(b.markdown)).toEqual([]);

    expect(verifyExportText("Authorization: [REDACTED:SECRET] leaked-auth")).toContain("authorization-header");
    expect(verifyExportText(JSON.stringify({ header: "Authorization: [REDACTED:SECRET] leaked-auth" }))).toContain("authorization-header");
    expect(verifyExportText('Authorization: "[REDACTED:SECRET]" leaked-quoted-auth')).toContain("authorization-header");
    expect(verifyExportText(JSON.stringify({ header: 'Authorization: "[REDACTED:SECRET]" leaked-quoted-auth' }))).toContain("authorization-header");
    expect(verifyExportText("Cookie: [REDACTED:SECRET] sid=xyz")).toContain("cookie-header");
    expect(verifyExportText('Cookie: "[REDACTED:SECRET]" sid=xyz')).toContain("cookie-header");
    expect(verifyExportText(JSON.stringify({ header: 'Cookie: "[REDACTED:SECRET]" sid=xyz' }))).toContain("cookie-header");
    expect(verifyExportText("Bearer [REDACTED:SECRET]tail99")).toContain("bearer");
    expect(verifyExportText("Authorization: [REDACTED:SECRET]\nCookie: [REDACTED:SECRET]\nBearer [REDACTED:SECRET]")).toEqual([]);

    const bQuoted = build({
      notes: 'Authorization: "[REDACTED:SECRET]" leaked-quoted-auth\nCookie: "[REDACTED:SECRET]" sid=quoted99\nAuthorization: "[REDACTED:SECRET]", comma-auth\nCookie: "[REDACTED:SECRET]", comma-cookie',
    });
    expect(bQuoted.data.notes).not.toContain("leaked-quoted-auth");
    expect(bQuoted.data.notes).not.toContain("sid=quoted99");
    expect(bQuoted.data.notes).not.toContain("comma-auth");
    expect(bQuoted.data.notes).not.toContain("comma-cookie");
    expect(verifyExportText(bQuoted.json)).toEqual([]);
    expect(verifyExportText(bQuoted.markdown)).toEqual([]);

    expect(verifyExportText('Authorization: "[REDACTED:SECRET]", comma-auth')).toContain("authorization-header");
    expect(verifyExportText(JSON.stringify({ header: 'Authorization: "[REDACTED:SECRET]", comma-auth' }))).toContain("authorization-header");
    expect(verifyExportText('Cookie: "[REDACTED:SECRET]", comma-cookie')).toContain("cookie-header");
    expect(verifyExportText(JSON.stringify({ header: 'Cookie: "[REDACTED:SECRET]", comma-cookie' }))).toContain("cookie-header");
    expect(verifyExportText(JSON.stringify({ header: "Authorization: '[REDACTED:SECRET]'" }))).toEqual([]);
    expect(verifyExportText(JSON.stringify({ header: "Cookie: '[REDACTED:SECRET]'" }))).toEqual([]);
    expect(verifyExportText(JSON.stringify({ header: "Authorization: '[REDACTED:SECRET]'\t" }))).toEqual([]);
    expect(verifyExportText(JSON.stringify({ header: "Cookie: '[REDACTED:SECRET]'\t" }))).toEqual([]);
  });
});

describe("cohortBundle: zero network", () => {
  it("never touches fetch, XHR, WebSocket, EventSource or sendBeacon while building", () => {
    const fetchSpy = vi.fn();
    const xhr = vi.fn();
    const ws = vi.fn();
    const es = vi.fn();
    const beacon = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    vi.stubGlobal("XMLHttpRequest", xhr);
    vi.stubGlobal("WebSocket", ws);
    vi.stubGlobal("EventSource", es);
    vi.stubGlobal("navigator", { sendBeacon: beacon });
    build({ notes: `${FAKE.openai} ${WIN_USERS}kk\\a me@example.com`, appState: { a: [1, 2, { b: "c" }] } });
    tryBuildCohortBundle({ kind: "feedback", notes: "x" });
    for (const spy of [fetchSpy, xhr, ws, es, beacon]) expect(spy).not.toHaveBeenCalled();
  });

  it("contains no network, IPC, or I/O references in its source (static guard)", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as { readFileSync: (p: URL, enc: "utf8") => string };
    for (const file of ["./cohortBundle.ts", "./CohortFeedbackModal.tsx"]) {
      const src = fs.readFileSync(new URL(file, import.meta.url), "utf8");
      const code = src
        .split("\n")
        .filter((l) => !l.trim().startsWith("//") && !l.trim().startsWith("*") && !l.trim().startsWith("/*"))
        .join("\n");
      for (const banned of [/\bfetch\s*\(/, /XMLHttpRequest/, /\bWebSocket\b/, /EventSource/, /sendBeacon/, /@tauri-apps/, /\binvoke\s*\(/, /node:(?:fs|http|https|net|child_process)/, /localStorage/, /sessionStorage/]) {
        expect(code, `${file} must not match ${String(banned)}`).not.toMatch(banned);
      }
    }
    const bundleSrc = fs.readFileSync(new URL("./cohortBundle.ts", import.meta.url), "utf8");
    expect(bundleSrc).not.toMatch(/^import\s/m);
  });
});
