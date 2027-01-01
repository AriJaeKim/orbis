import type { CreatedProjectPayload } from "../components/project-create";
import { formatOrchestratorLabel, formatPriorityLabel } from "../releaseUx";
import type { ExperienceMode } from "../shellState";

export function ProjectThreads({ projects, mode, onOpen, showGoal }: {
  showGoal?: boolean;
  projects: readonly CreatedProjectPayload[];
  mode: ExperienceMode;
  onOpen?: (id: string) => void;
}) {
  if (!projects.length) return null;
  return (
    <div className="chips start" aria-label="Created projects" data-testid="created-projects-strip">
      {projects.map(({ id, name, goal, priority, orchestrator, orchestratorThreadId }) => (
        <span key={id} className="chip" data-project-priority={priority}>
          {name} · {formatPriorityLabel(priority, mode)} · {formatOrchestratorLabel(orchestrator)}
          {showGoal && goal && <span>{goal}</span>}
          {orchestratorThreadId && onOpen && (
            <button type="button" className="btn" aria-label={`Open Orchestrator for ${name}`}
              onClick={() => onOpen(orchestratorThreadId)}>Open Orchestrator</button>
          )}
        </span>
      ))}
    </div>
  );
}
