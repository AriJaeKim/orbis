/** Cap on unbounded quantifiers (`*`, `+`, `{n,}`) per regex: bounds polynomial backtracking like `.*.*.*.*`. */
export const MAX_UNBOUNDED_QUANTIFIERS = 3;
/** Cap on `*` wildcard groups per glob. */
export const MAX_GLOB_WILDCARDS = 8;

const BRACE_QUANTIFIER = /^\{\d+(,\d*)?\}/;

export interface RegexScan {
  /** A quantified group contains a quantifier or an alternation (e.g. `(a+)+`, `(a|a)+`). */
  nestedOrAlternatedQuantifier: boolean;
  /** Contains a backreference (backslash-digit or k-named). */
  backreference: boolean;
  /** Count of unbounded quantifiers: `*`, `+`, `{n,}`. */
  unboundedQuantifiers: number;
}

/** Single linear pass over a regex source that finds ReDoS-prone constructs. */
export function scanRegex(src: string): RegexScan {
  const scan: RegexScan = { nestedOrAlternatedQuantifier: false, backreference: false, unboundedQuantifiers: 0 };
  // stack entry: whether this group (so far) contains a quantifier / an alternation
  const stack: { quant: boolean; alt: boolean }[] = [];
  let inClass = false;
  let prevQuant = false;
  const brace = (at: number): string | null => BRACE_QUANTIFIER.exec(src.slice(at))?.[0] ?? null;
  const markQuant = () => { if (stack.length) stack[stack.length - 1].quant = true; };
  for (let i = 0; i < src.length; i++) {
    const c = src[i];
    if (c === "\\") {
      const n = src[i + 1];
      if (!inClass && n !== undefined && ((n >= "1" && n <= "9") || (n === "k" && src[i + 2] === "<"))) scan.backreference = true;
      i++; prevQuant = false; continue;
    }
    if (inClass) { if (c === "]") inClass = false; continue; }
    if (c === "[") { inClass = true; prevQuant = false; continue; }
    if (c === "(") {
      stack.push({ quant: false, alt: false });
      if (src[i + 1] === "?") { // skip group prefix: (?: (?= (?! (?<= (?<! (?<name>
        i++;
        if (src[i + 1] === "<" && src[i + 2] !== "=" && src[i + 2] !== "!") i = Math.max(i, src.indexOf(">", i));
        else if (src[i + 1] === "<") i += 2;
        else if (src[i + 1] === ":" || src[i + 1] === "=" || src[i + 1] === "!") i++;
      }
      prevQuant = false; continue;
    }
    if (c === "|") { if (stack.length) stack[stack.length - 1].alt = true; prevQuant = false; continue; }
    if (c === ")") {
      const inner = stack.pop() ?? { quant: false, alt: false };
      const next = src[i + 1];
      const groupQuantified = next === "*" || next === "+" || (next === "{" && brace(i + 1) !== null);
      if ((inner.quant || inner.alt) && groupQuantified) scan.nestedOrAlternatedQuantifier = true;
      if (stack.length) {
        const top = stack[stack.length - 1];
        top.quant ||= inner.quant;
        top.alt ||= inner.alt;
      }
      prevQuant = false; continue;
    }
    if (c === "*" || c === "+") {
      if (!prevQuant) { scan.unboundedQuantifiers++; markQuant(); }
      prevQuant = true; continue;
    }
    if (c === "?") {
      if (!prevQuant) { markQuant(); prevQuant = true; } else prevQuant = false; // lazy marker
      continue;
    }
    if (c === "{") {
      const q = brace(i);
      if (q) {
        scan.unboundedQuantifiers += q.endsWith(",}") ? 1 : 0;
        markQuant();
        i += q.length - 1; prevQuant = true; continue;
      }
    }
    prevQuant = false;
  }
  return scan;
}

/** True if the regex source has a quantified group that contains a quantifier or alternation (e.g. `(a+)+`, `(a|a)+`, `(a){2}`-with-inner-quantifier). */
export function hasNestedQuantifier(src: string): boolean {
  return scanRegex(src).nestedOrAlternatedQuantifier;
}
