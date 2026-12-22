/* Settings: restart the daemon once its running work has finished. */
(function (host) {
  "use strict";
  const {mount, el, button} = host.FWOperatorPanel;
  const DRAIN_REFRESH_MS = 2_000;
  const STATE_TEXT = {
    serving: "No restart pending",
    draining: "Waiting for running work to finish. New work is refused until the restart.",
    cutover: "Work finished. Restarting now.",
    stopping: "Restarting now.",
  };
  const CENSUS_TEXT = {
    admission_permits: "requests in progress",
    prompts: "prompts",
    delegates: "delegates",
    harness_runs: "harness runs",
    scripts: "scripts",
    journal_workers: "recorded turns",
    mailbox_sends: "mailbox sends",
    callbacks: "callbacks",
  };
  const ENDED_TEXT = {
    cancelled: "The last restart request was cancelled.",
    deadline_reached: "The last restart request reached its deadline with work still running.",
    relaunch_unavailable: "The last restart was abandoned because the replacement could not be prepared.",
  };
  const RESULT_TEXT = {
    restarted: "Last restart succeeded.",
    stopped: "Last restart was not completed because the daemon was stopped.",
    old_process_still_running: "Last restart failed: the old process did not exit.",
    launch_failed: "Last restart failed: the new process could not start.",
    pending_heartbeat: "Last restart started a new process, which has not reported yet.",
  };
  const UNSUPPORTED_TEXT = {
    shared_state: "this daemon shares its state with another one",
    run_overrides: "it was started with one-off options that a restart would lose",
    daemon_loop_not_running: "it is still starting",
  };

  // Not the shared panel `request`: the status body carries `restart` beside an updater error.
  async function request(path, payload) {
    const options = {method: payload ? "POST" : "GET", credentials: "same-origin", cache: "no-store", redirect: "error"};
    if (payload) {
      options.headers = {"Content-Type": "application/json"};
      options.body = JSON.stringify(payload);
    }
    const response = await (host.fwPrivateFetch || host.fetch).call(host, path, options);
    const data = await response.json().catch(() => null);
    if (payload ? !response.ok : !data?.restart) {
      throw new Error("HTTP " + response.status + " · " + (data?.error?.code || "Invalid daemon response"));
    }
    return data;
  }

  function waitingFor(census) {
    const parts = Object.entries(CENSUS_TEXT)
      .filter(([key]) => census?.[key] !== 0)
      .map(([key, label]) => (census?.[key] ?? "unknown") + " " + label);
    return parts.length ? "Still running: " + parts.join(", ") : "Nothing is running.";
  }

  mount("restartPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const state = el("p"), detail = el("p"), last = el("p"), actions = el("div");
    content.append(state, detail, last, actions);
    let timer, shown;

    async function postJson(path, payload, message) {
      render((await request(path, payload)).restart);
      return message;
    }
    const restart = button("Restart when idle", () =>
      run(() => postJson(V1_ROUTES.postUpdaterRestartWhenIdle, {}, "Restart requested")));
    const cancel = button("Cancel restart", () =>
      run(() => postJson(V1_ROUTES.postUpdaterRestartCancel, {request_id: shown.request_id}, "Restart cancelled")));
    const force = button("Restart now", () => {
      if (!host.confirm("Restart now and interrupt the work that is still running?")) return;
      run(() => postJson(V1_ROUTES.postUpdaterRestartForce,
        {request_id: shown.request_id, interrupt_running_work: true}, "Restarting"));
    });
    actions.append(restart, cancel, force);

    function render(view) {
      shown = view;
      const serving = view.state === "serving", draining = view.state === "draining";
      state.textContent = view.supported
        ? STATE_TEXT[view.state] || view.state
        : "This daemon cannot restart itself: " +
          (UNSUPPORTED_TEXT[view.unsupported_reason] || view.unsupported_reason) + ".";
      detail.textContent = draining
        ? waitingFor(view.census) + " " + Math.ceil((view.remaining_ms || 0) / 1000) + " s left, then " +
          (view.on_deadline === "restart" ? "the restart interrupts it." : "the request is dropped.")
        : ENDED_TEXT[view.last_outcome] || "";
      last.textContent = view.last_restart
        ? (RESULT_TEXT[view.last_restart.outcome] || view.last_restart.outcome) +
          (view.last_restart.error ? " " + view.last_restart.error : "")
        : "";
      restart.hidden = !serving;
      restart.disabled = !view.supported;
      cancel.hidden = force.hidden = !draining;
      host.clearTimeout(timer);
      if (!serving) timer = host.setTimeout(follow, DRAIN_REFRESH_MS);
    }

    // The daemon does not answer while it is being replaced, so keep asking.
    async function follow() {
      try {
        render((await request(V1_ROUTES.getUpdaterStatus)).restart);
      } catch {
        state.textContent = "Waiting for the daemon to come back.";
        detail.textContent = "";
        cancel.hidden = force.hidden = true;
        timer = host.setTimeout(follow, DRAIN_REFRESH_MS);
      }
    }
    return async () => render((await request(V1_ROUTES.getUpdaterStatus)).restart);
  });
})(window);
