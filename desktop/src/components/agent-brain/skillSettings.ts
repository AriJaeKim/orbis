import { useEffect, useState, type Dispatch } from "react";
import { V1_ROUTES } from "../../generated/v1-client";
import { asObject, s4Json, type Json } from "../../panelS4Feeds";
import { isSkillTrustTier, type AgentBrainAction, type SkillEntry } from "./agentBrainState";

const identifier = /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/;

function parseSkills(items: unknown): SkillEntry[] {
  if (!Array.isArray(items) || items.length > 128) throw new Error("Invalid skills");
  const ids = new Set<string>();
  const names = new Set<string>();
  return items.map((value) => {
    const item = asObject(value, "skill");
    const { id, name, path, triggerDescription, enabled, trustTier } = item;
    if (Object.keys(item).length !== (trustTier === undefined ? 5 : 6) ||
        !isSkillTrustTier(trustTier) ||
        typeof id !== "string" || !identifier.test(id) || ids.has(id) ||
        typeof name !== "string" || !identifier.test(name) || names.has(name.toLowerCase()) ||
        typeof path !== "string" || (path !== `skills/${name}/SKILL.md` && path !== `.agents/skills/${name}/SKILL.md`) || typeof enabled !== "boolean" ||
        typeof triggerDescription !== "string" || [...triggerDescription].length > 1024 || /[\x00-\x1f\x7f-\x9f]/.test(triggerDescription)) {
      throw new Error("Invalid skill");
    }
    ids.add(id);
    names.add(name.toLowerCase());
    return { id, name, path, triggerDescription, enabled, ...(trustTier === undefined ? {} : { trustTier }) };
  });
}

function snapshot(reply: Json) {
  const skills = parseSkills(reply.skills);
  if (reply.ok !== true || typeof reply.configured !== "boolean" || (!reply.configured && skills.length)) {
    throw new Error("Invalid skills reply");
  }
  // A first install can start from local drafts. An explicitly cleared list must stay empty.
  return reply.configured ? skills : null;
}

export async function loadSkills() {
  return snapshot(await s4Json("GET", V1_ROUTES.getSkills));
}

export async function applySkills(draft: SkillEntry[], read = s4Json) {
  const skills = parseSkills(draft);
  const saved = snapshot(await read("PUT", V1_ROUTES.putSkills, { skills }));
  // The daemon omits the default trust tier on readback.
  const canonical = (skill: SkillEntry) => ({ ...skill, path: `skills/${skill.name}/SKILL.md`, trustTier: skill.trustTier ?? "trusted_local" });
  return { ok: saved !== null && JSON.stringify(saved.map(canonical)) === JSON.stringify(skills.map(canonical)) };
}

export function useSkillSettings(load: typeof loadSkills | undefined, dispatch: Dispatch<AgentBrainAction>) {
  const [status, setStatus] = useState(load ? "loading" : "ready");
  const [appliedSkills, setAppliedSkills] = useState<SkillEntry[]>();
  // eslint-disable-next-line no-restricted-syntax -- synchronize the initial daemon snapshot, ignoring late replies after unmount.
  useEffect(() => {
    if (!load) return;
    let live = true;
    void load().then((skills) => {
      if (!live) return;
      if (skills) {
        dispatch({ type: "load_skills", skills });
        setAppliedSkills(skills);
      }
      setStatus("ready");
    }, () => { if (live) setStatus("failed"); });
    return () => { live = false; };
  }, [load, dispatch]);
  const skillNotice = status === "loading" ? "Reading daemon skills..."
    : status === "failed" ? "Skills unavailable. Reopen the panel to retry." : undefined;
  return { appliedSkills, setAppliedSkills, skillNotice };
}
