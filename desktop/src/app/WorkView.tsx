import { Suspense, type ComponentProps } from "react";
import type { CreatedProjectPayload } from "../components/project-create";
import { isDefaultUiMode } from "../releaseUx";
import { ProjectScope, ScopedProject, WorkInbox } from "../routeRegistry";
import type { ExperienceMode } from "../shellState";
import { intentProps } from "../useIdlePreload";
import { ProjectThreads } from "./ProjectThreads";

interface WorkViewProps {
  projects: readonly CreatedProjectPayload[];
  projectId: string;
  onProjectChange: (id: string) => void;
  projectNotice: string | null;
  mode: ExperienceMode;
  live: boolean;
  threads: ComponentProps<typeof ScopedProject>["threads"];
  onOpenThread: (id: string) => void;
  onNewProject: () => void;
  onNewProjectIntent: () => void;
}

export function WorkView({
  projects, projectId, onProjectChange, projectNotice, mode, live, threads, onOpenThread, onNewProject, onNewProjectIntent,
}: WorkViewProps) {
  return (
    <div className="stack">
      <h1>Work</h1>
      <ProjectScope projects={projects} value={projectId} onChange={onProjectChange} />
      <div className="np-cta-row">
        <button
          type="button"
          className={`btn primary np-cta-btn${isDefaultUiMode(mode) ? " is-prominent" : ""}`}
          data-testid="new-project-btn"
          data-prominent={isDefaultUiMode(mode) ? "true" : "false"}
          onClick={onNewProject}
          {...intentProps(onNewProjectIntent)}
        >
          + New Project
        </button>
      </div>
      {projectNotice && <div role="status">{projectNotice}</div>}
      <ProjectThreads projects={projects.filter(p => !projectId || p.id === projectId)}
        mode={mode} onOpen={onOpenThread} showGoal />
      {projectId && projects.some(p => p.id === projectId) && (
        <ScopedProject key={projectId} id={projectId} live={live}
          threads={threads} onOpen={onOpenThread} />
      )}
      {projectId && !projects.some(p => p.id === projectId) && <p role="status">Project unavailable</p>}
      <Suspense fallback={<p role="status">Loading work…</p>}><WorkInbox /></Suspense>
    </div>
  );
}
