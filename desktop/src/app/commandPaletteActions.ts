import type { Dispatch, SetStateAction } from "react";
import type { CommandPaletteAction } from "../components/CommandPalette";
import { DYNAMIC_RAG_CARD_ID } from "../components/dynamic-rag/dynamicRagModel";
import { PROMPTER_LABEL } from "../prompterShell";
import { DESTINATIONS, ROUTE_KEYWORDS, SECTIONS, type Route } from "../routeRegistry";
import { saveMinimizedMap } from "../shellState";

interface CommandPaletteOptions {
  busy: boolean;
  chatOpen: boolean;
  threadsOpen: boolean;
  subagentsOpen: boolean;
  selectView: (id: Route) => void;
  refresh: () => Promise<void>;
  setMinimized: Dispatch<SetStateAction<Record<string, boolean>>>;
  toggleChat: () => void;
  setThreadsOpen: (open: boolean) => void;
  openSubagents: () => void;
  closeSubagents: () => void;
  openNewProject: () => void;
  openOnboarding: () => void;
}

export function buildCommandPaletteActions({
  busy, chatOpen, threadsOpen, subagentsOpen, selectView, refresh, setMinimized,
  toggleChat, setThreadsOpen, openSubagents, closeSubagents, openNewProject, openOnboarding,
}: CommandPaletteOptions): CommandPaletteAction[] {
  return [
    ...[...DESTINATIONS, ...SECTIONS].map(({ id, label }) => ({
      id: "view-" + id, category: "View" as const, label: "Switch to " + label,
      keywords: [id, ...(ROUTE_KEYWORDS[id] ?? [])],
      onSelect: () => selectView(id),
    })).filter(action => action.id !== "view-overview"),
    {
      id: "action-new-project",
      category: "Action",
      label: "Create New Project",
      keywords: ["new", "project", "create", "workspace"],
      onSelect: openNewProject,
    },
    {
      id: "action-refresh",
      category: "Action",
      label: "Refresh Status & Meters",
      keywords: ["refresh", "reload", "sync", "status"],
      disabled: busy,
      onSelect: () => { void refresh(); },
    },
    {
      id: "action-fleet-mesh",
      category: "Fleet",
      label: "Open Fleet Mesh Sharing",
      keywords: ["toggle", "fleet", "mesh", "sharing", "tailscale"],
      onSelect: () => {
        selectView("updates");
        setMinimized((prev) => {
          if (!prev["fleet-mesh-sharing"]) return prev;
          const next = { ...prev, "fleet-mesh-sharing": false };
          saveMinimizedMap(next);
          return next;
        });
      },
    },
    {
      id: "action-dynamic-rag",
      category: "Fleet",
      label: "Open Dynamic RAG Mode Settings",
      keywords: ["rag", "auto", "mix", "match", "embeddings", "symbol", "sources", "project"],
      onSelect: () => {
        selectView("updates");
        setMinimized((prev) => {
          if (!prev[DYNAMIC_RAG_CARD_ID]) return prev;
          const next = { ...prev, [DYNAMIC_RAG_CARD_ID]: false };
          saveMinimizedMap(next);
          return next;
        });
      },
    },
    {
      id: "action-theme-studio",
      category: "Settings",
      label: "Open Theme Studio",
      keywords: ["theme", "colors", "palette", "appearance", "dark", "light"],
      onSelect: () => {
        selectView("updates");
        setMinimized((prev) => {
          if (prev["fleet-theme-studio"] === false) return prev;
          const next = { ...prev, "fleet-theme-studio": false };
          saveMinimizedMap(next);
          return next;
        });
      },
    },
    {
      id: "action-diagnostics",
      category: "Safety",
      label: "Open Diagnostics",
      keywords: ["diagnostics", "license", "verification", "audit"],
      onSelect: () => selectView("diagnostics"),
    },
    {
      id: "action-prompter",
      category: "Tools",
      label: chatOpen ? `Close ${PROMPTER_LABEL}` : `Open ${PROMPTER_LABEL}`,
      keywords: ["orchestrator", "chat", "prompter"],
      onSelect: toggleChat,
    },
    {
      id: "action-threads",
      category: "Tools",
      label: chatOpen && threadsOpen ? "Hide Threads Drawer" : "Show Threads Drawer",
      keywords: ["threads", "conversations", "drawer"],
      onSelect: () => {
        if (!chatOpen) selectView("chats");
        setThreadsOpen(!chatOpen || !threadsOpen);
      },
    },
    {
      id: "action-subagents",
      category: "Tools",
      label: subagentsOpen ? "Hide Subagent Inspector" : "Show Subagent Inspector",
      keywords: ["subagents", "delegates", "inspector", "tree", "logs"],
      onSelect: () => { if (subagentsOpen) closeSubagents(); else openSubagents(); },
    },
    {
      id: "action-settings",
      category: "Settings",
      label: "Open Settings & Onboarding",
      keywords: ["settings", "preferences", "mode", "onboarding"],
      onSelect: openOnboarding,
    },
  ];
}
