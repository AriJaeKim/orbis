import { useState } from "react";
import { AutomationBlueprints } from "./AutomationBlueprints";
import { ScheduledTasksPanel, type ScheduledTasksPanelProps } from "./ScheduledTasksPanel";

/** The schedule list, plus blueprints when it is backed by the daemon. A new schedule reloads the list. */
export function SchedulesView(props: ScheduledTasksPanelProps) {
  const [revision, setRevision] = useState(0);
  return (
    <>
      <ScheduledTasksPanel key={revision} {...props} />
      {props.client && <AutomationBlueprints onCreated={() => setRevision(n => n + 1)} />}
    </>
  );
}
