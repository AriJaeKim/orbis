import { expect, it } from "vitest";
import { applySkills } from "./skillSettings";

it("accepts an omitted default tier on save but detects a changed tier", async () => {
  const skill = {
    id: "local", name: "local", path: ".agents/skills/local/SKILL.md",
    triggerDescription: "Local test", enabled: true,
  };
  const read = async () => ({ ok: true, configured: true, skills: [{ ...skill, path: "skills/local/SKILL.md" }] });
  await expect(applySkills([{ ...skill, path: "skills/../SKILL.md" }], read)).rejects.toThrow("Invalid skill");
  expect(await applySkills([{ ...skill, trustTier: "trusted_local" }], read)).toEqual({ ok: true });
  expect(await applySkills([{ ...skill, trustTier: "untrusted_external" }], read)).toEqual({ ok: false });
});
