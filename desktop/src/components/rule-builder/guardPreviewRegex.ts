import { analyseRegex, RULE_LIMITS } from "./ruleBuilderModel";

// ---------------------------------------------------------------------------------------------
// Strict regex safety check for preview stub / contract verification
// ---------------------------------------------------------------------------------------------

interface BranchState {
  startsWithRepeat: boolean;
  seenNonNullable: boolean;
  prevRepeats: boolean;
  nullable: boolean;
}

interface GroupFrame {
  branches: BranchState[];
  current: BranchState;
}

function createBranchState(): BranchState {
  return {
    startsWithRepeat: false,
    seenNonNullable: false,
    prevRepeats: false,
    nullable: true,
  };
}

function readQuantifier(
  src: string,
  index: number,
): { length: number; repeats: boolean; nullable: boolean } {
  const c = src[index];
  if (c === undefined) return { length: 0, repeats: false, nullable: false };
  let length = 0;
  let repeats = false;
  let nullable = false;

  if (c === "*") {
    length = 1;
    repeats = true;
    nullable = true;
  } else if (c === "+") {
    length = 1;
    repeats = true;
    nullable = false;
  } else if (c === "?") {
    length = 1;
    repeats = false;
    nullable = true;
  } else if (c === "{") {
    const match = /^\{(\d+)(?:,(\d*))?\}/.exec(src.slice(index));
    if (match) {
      length = match[0].length;
      const min = Number(match[1]);
      const hasComma = match[2] !== undefined;
      const max = hasComma ? (match[2] === "" ? Number.POSITIVE_INFINITY : Number(match[2])) : min;
      repeats = max > 1;
      nullable = min === 0;
    }
  }

  if (length > 0 && src[index + length] === "?") {
    length += 1; // lazy modifier
  }
  return { length, repeats, nullable };
}

function applyAtomToBranch(
  branch: BranchState,
  atom: { nullable: boolean; startsWithRepeat: boolean; endsWithRepeat: boolean },
  quant: { repeats: boolean; nullable: boolean },
): boolean {
  const itemNullable = atom.nullable || quant.nullable;
  const itemStartsRepeat = quant.repeats || atom.startsWithRepeat;
  const itemEndsRepeat = quant.repeats || atom.endsWithRepeat;

  if (branch.prevRepeats && itemStartsRepeat) {
    return false;
  }
  if (!branch.seenNonNullable && itemStartsRepeat) {
    branch.startsWithRepeat = true;
  }
  if (!itemNullable) {
    branch.seenNonNullable = true;
    branch.nullable = false;
    branch.prevRepeats = itemEndsRepeat;
  } else {
    branch.prevRepeats = branch.prevRepeats || itemEndsRepeat;
  }
  return true;
}

/**
 * Returns true iff `pattern` is syntactically valid and free of catastrophic-backtracking hazards:
 * rejects nested quantifiers (`(?:[a-z]+)+`), repeated groups with alternation, backreferences,
 * lookarounds, adjacent/nullable-separated overlapping repetitions (`\w+\w+`, `.*.*`, `.+.+`),
 * excessive wildcards, and overlong patterns.
 */
export function isSafePreviewRegex(pattern: string): boolean {
  if (typeof pattern !== "string" || pattern.length === 0 || pattern.length > RULE_LIMITS.maxPatternChars) {
    return false;
  }
  if (analyseRegex(pattern, { rejectBroad: false }) !== null) {
    return false;
  }

  const root: GroupFrame = { branches: [], current: createBranchState() };
  const stack: GroupFrame[] = [root];

  for (let i = 0; i < pattern.length; ) {
    const c = pattern[i];
    const top = stack[stack.length - 1];

    if (c === "|") {
      top.branches.push(top.current);
      top.current = createBranchState();
      i += 1;
      continue;
    }

    if (c === "(") {
      let nextIdx = i + 1;
      if (pattern[nextIdx] === "?") {
        const mod = pattern.slice(nextIdx, nextIdx + 3);
        if (mod.startsWith("?=") || mod.startsWith("?!") || mod.startsWith("?<=") || mod.startsWith("?<!")) {
          return false; // reject lookarounds in preview regexes
        }
        if (mod.startsWith("?:")) {
          nextIdx += 2;
        } else if (mod.startsWith("?<")) {
          const end = pattern.indexOf(">", nextIdx);
          if (end === -1) return false;
          nextIdx = end + 1;
        } else {
          return false;
        }
      }
      stack.push({ branches: [], current: createBranchState() });
      i = nextIdx;
      continue;
    }

    if (c === ")") {
      if (stack.length <= 1) return false;
      const closed = stack.pop()!;
      closed.branches.push(closed.current);
      const quant = readQuantifier(pattern, i + 1);
      const groupNullable = closed.branches.some((b) => b.nullable);
      const groupStartsRepeat = closed.branches.some((b) => b.startsWithRepeat);
      const groupEndsRepeat = closed.branches.some((b) => b.prevRepeats);
      if (quant.repeats && (groupStartsRepeat || groupEndsRepeat || closed.branches.length > 1)) {
        return false;
      }
      const parent = stack[stack.length - 1];
      if (
        !applyAtomToBranch(
          parent.current,
          {
            nullable: groupNullable,
            startsWithRepeat: groupStartsRepeat,
            endsWithRepeat: groupEndsRepeat,
          },
          quant,
        )
      ) {
        return false;
      }
      i += 1 + quant.length;
      continue;
    }

    // Parse a single atom: escape, character class, assertion, or literal.
    let atomEnd = i + 1;
    let atomNullable = false;

    if (c === "\\") {
      const next = pattern[i + 1];
      if (next === undefined) return false;
      atomNullable = next === "b" || next === "B";
      atomEnd = i + 2;
    } else if (c === "[") {
      let j = i + 1;
      while (j < pattern.length) {
        if (pattern[j] === "\\") {
          j += 2;
          continue;
        }
        if (pattern[j] === "]") {
          break;
        }
        j += 1;
      }
      if (j >= pattern.length) return false;
      atomEnd = j + 1;
    } else if (c === "^" || c === "$") {
      atomNullable = true;
      atomEnd = i + 1;
    }

    const quant = readQuantifier(pattern, atomEnd);
    if (
      !applyAtomToBranch(
        top.current,
        { nullable: atomNullable, startsWithRepeat: false, endsWithRepeat: false },
        quant,
      )
    ) {
      return false;
    }
    i = atomEnd + quant.length;
  }

  return stack.length === 1;
}
