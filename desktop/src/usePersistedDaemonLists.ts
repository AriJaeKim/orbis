// Projects and custom providers the user saved from Desktop. With a live daemon (the Tauri window or a daemon-hosted
// page) every save goes to fw-daemon first and the list is rehydrated from it, so a restart keeps them and a failed save
// is reported instead of silently "succeeding" in window-local state. Without a daemon (the offline demo) the lists stay
// session-local and say so.

import { useCallback, useRef, useState, type RefObject } from "react";
import { isLiveTauri, isOfflineError } from "./api";
import { isBrowserDaemonActive } from "./browserDaemonTransport";
import type { SavedProviderPayload } from "./components/add-provider";
import type { CreatedProjectPayload } from "./components/project-create";
import { listDaemonProjects, listDaemonProviders, saveDaemonProject, saveDaemonProvider } from "./daemonPersistence";
import { saveErrorText } from "./format";

export type SaveOutcome = Promise<string | null> | undefined;

const hasDaemon = (): boolean => isLiveTauri() || isBrowserDaemonActive();
const DISCONNECTED = "The daemon disconnected. Try again after it reconnects.";

function providerNotice(payload: SavedProviderPayload, persisted: boolean): string {
  const authSummary = payload.apiKeyEnvRef ? `env ${payload.apiKeyEnvRef}` : payload.hasMaskedApiKey ? "masked key" : "no key";
  const slots = `${payload.maxConcurrentSlots} slot${payload.maxConcurrentSlots === 1 ? "" : "s"}`;
  const where = persisted ? "" : " — demo only, not saved to the daemon";
  return `Saved provider "${payload.name}" (${payload.category}, ${slots}, ${authSummary})${where}.`;
}

export function usePersistedDaemonLists(
  describeProject: (project: CreatedProjectPayload) => string,
  browserDaemonSeen?: RefObject<boolean>,
) {
  const [createdProjects, setCreatedProjects] = useState<CreatedProjectPayload[]>([]);
  const [projectNotice, setProjectNotice] = useState<string | null>(null);
  const [savedProviders, setSavedProviders] = useState<SavedProviderPayload[]>([]);
  const [savedProviderNotice, setSavedProviderNotice] = useState<string | null>(null);

  // Track only writes that race the latest snapshot. A later reload is authoritative again.
  const pendingLoad = useRef<{ projects: Set<string>; providers: Set<string> } | null>(null);

  const rehydrate = useCallback(async () => {
    if (!hasDaemon()) return;
    const load = { projects: new Set<string>(), providers: new Set<string>() };
    pendingLoad.current = load;
    const [projects, providers] = await Promise.allSettled([listDaemonProjects(), listDaemonProviders()]);
    if (pendingLoad.current !== load) return;
    pendingLoad.current = null;
    if (projects.status === "fulfilled") {
      setCreatedProjects((prev) => [
        ...prev.filter((p) => load.projects.has(p.id)),
        ...projects.value.filter((p) => !load.projects.has(p.id)),
      ]);
    } else if (!load.projects.size && !isOfflineError(projects.reason)) {
      setProjectNotice(`Could not load saved projects: ${saveErrorText(projects.reason)}`);
    }
    if (providers.status === "fulfilled") {
      setSavedProviders((prev) => [
        ...providers.value.filter((p) => !load.providers.has(p.providerId)),
        ...prev.filter((p) => load.providers.has(p.providerId)),
      ]);
    } else if (!load.providers.size && !isOfflineError(providers.reason)) {
      setSavedProviderNotice(`Could not load saved providers: ${saveErrorText(providers.reason)}`);
    }
  }, []);

  const createProject = useCallback((
    project: CreatedProjectPayload, onSaved?: (saved: CreatedProjectPayload) => void,
  ): SaveOutcome => {
    if (!hasDaemon()) {
      // Only a standalone demo can close the dialog without a daemon acknowledgement.
      if (browserDaemonSeen?.current) return Promise.resolve(`Project was not saved: ${DISCONNECTED}`);
      pendingLoad.current?.projects.add(project.id);
      setCreatedProjects((prev) => [project, ...prev]);
      setProjectNotice(`${describeProject(project)} Demo only — not saved to the daemon.`);
      return undefined;
    }
    return saveDaemonProject(project).then(
      (saved) => {
        pendingLoad.current?.projects.add(saved.id);
        setCreatedProjects((prev) => [saved, ...prev.filter((p) => p.id !== saved.id)]);
        setProjectNotice(describeProject(saved));
        onSaved?.(saved);
        return null;
      },
      (error: unknown) => `Project was not saved: ${saveErrorText(error)}`,
    );
  }, [browserDaemonSeen, describeProject]);

  const saveProvider = useCallback((payload: SavedProviderPayload): SaveOutcome => {
    const keep = (saved: SavedProviderPayload, persisted: boolean) => {
      pendingLoad.current?.providers.add(saved.providerId);
      setSavedProviders((prev) => [...prev.filter((p) => p.providerId !== saved.providerId), saved]);
      setSavedProviderNotice(providerNotice(saved, persisted));
    };
    if (!hasDaemon()) {
      if (browserDaemonSeen?.current) return Promise.resolve(`Provider was not saved: ${DISCONNECTED}`);
      keep(payload, false);
      return undefined;
    }
    return saveDaemonProvider(payload).then(
      (saved) => {
        keep(saved, true);
        return null;
      },
      (error: unknown) => `Provider was not saved: ${saveErrorText(error)}`,
    );
  }, [browserDaemonSeen]);

  return {
    createdProjects, projectNotice, setProjectNotice,
    savedProviders, savedProviderNotice, setSavedProviderNotice,
    rehydrate, createProject, saveProvider,
  };
}
