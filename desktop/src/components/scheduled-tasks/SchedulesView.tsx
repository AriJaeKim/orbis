import { useState } from "react";
import { AutomationBlueprints } from "./AutomationBlueprints";
import { ScheduleIncidents } from "./ScheduleIncidents";
import { ScheduledTasksPanel, type ScheduledTasksPanelProps } from "./ScheduledTasksPanel";

/** The schedule list, plus incidents and blueprints when it is backed by the daemon. A new schedule reloads the list. */
export function SchedulesView(props: ScheduledTasksPanelProps) {
  const [revision, setRevision] = useState(0);
  return (
    <>
      <ScheduledTasksPanel key={revision} {...props} />
      {props.client && <ScheduleIncidents />}
      {props.client && <AutomationBlueprints onCreated={() => setRevision(n => n + 1)} />}
    </>
  );
}
