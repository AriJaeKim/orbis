//! Dashboard bundles built into the daemon, with their parts already joined.
//!
//! Part order must match the list in `web/assets/bundles/<name>`. A test in
//! [`super::bundles`] compares every entry with the files on disk.
use super::embedded_assets::EMBEDDED_WEB_UI_ASSETS;
use super::{WEB_UI_CONTENT_TYPE_CSS as CSS, WEB_UI_CONTENT_TYPE_JS as JS};

type EmbeddedAsset = (&'static str, &'static str, &'static [u8]);

/// Every asset a daemon without a `ui_dir` can serve.
pub(super) fn embedded_assets() -> impl Iterator<Item = EmbeddedAsset> {
    EMBEDDED_WEB_UI_ASSETS.iter().chain(EMBEDDED_WEB_UI_BUNDLES).copied()
}

pub(super) const EMBEDDED_WEB_UI_BUNDLES: &[EmbeddedAsset] = &[
    ("bundles/dashboard.css", CSS, concat!(
        include_str!("../../../../../../web/assets/bundles/dashboard/01.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/02.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/03.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/04.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/05.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/06.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/07.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/08.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/09.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/10.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/11.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/12.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/13.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/14.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/15.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/16.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/17.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/18.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/19.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/20.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/21.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/22.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/23.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/24.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/25.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/26.css"),
        include_str!("../../../../../../web/assets/bundles/dashboard/27.css"),
    ).as_bytes()),
    ("bundles/overview-extras.css", CSS, include_str!("../../../../../../web/assets/bundles/overview-extras.css").as_bytes()),
    ("bundles/boot-extras.css", CSS, include_str!("../../../../../../web/assets/bundles/boot-extras.css").as_bytes()),
    ("bundles/overview-panels.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/overview-panels/01-flow-stage-count.js"),
        include_str!("../../../../../../web/assets/bundles/overview-panels/02-make-view.js"),
        include_str!("../../../../../../web/assets/bundles/overview-panels/03-render-orbis-flowchart.js"),
    ).as_bytes()),
    ("bundles/dashboard.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/dashboard/01-copy-feedback-duration-ms.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/02-setup-automation.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/03-populate-composer-computers.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/04-normalize-pref-orbit.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/05-default-providers-catalog.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/06-render-providers-models-settings.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/61-custom-provider-sync.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/07-bind-delegate-launch.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/08-render-pro-env-settings.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/09-save-maximize-usage.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/10-render-maximize-usage.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/11-compute-prioritization-plan.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/12-clamp-popover-to-viewport.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/13-apply-mode.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/14-apply-theme-palette-vars.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/15-synthesize-vibe-theme.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/16-companion.js"),
        include_str!("../../../../../../web/assets/bundles/boot/reviews.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/16-render-companion-widget.js"),
        include_str!("../../../../../../web/assets/bundles/boot/quick.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/17-render-overview-status.js"),
        include_str!("../../../../../../web/assets/bundles/boot/cockpit.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/17-home.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/18-render-pipeline.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/19-render-fleet.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/20-fleet-infra-decorate.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/21-apply-ring-layout-to-nodes.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/22-emit-real-trace.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/23-sync-thread-nodes.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/24-apply-live-to-orbit.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/25-get-node-reading.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/26-is-node-moving-in2-d.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/27-build-orbital-rings.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/28-wire-canvas-interaction.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/29-update-cam-hud.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/30-set-mode.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/31-set-license-tag.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/32-create-rag-trace-card.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/33-update-trace-row-element.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/34-sync-orch-working-bubble.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/35-read-turn-messages.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/36-show-route-decision.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/37-add-entry.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/38-run-live-orch-prompt.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/39-update-goal-clarity.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/40-prompt-console-state.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/41-sync-prompt-console-with-live.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/42-thread-busy-retry-ms.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/43-read-onboarding-cache.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/44-apply-onboarding-selection.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/45-ingest-attached-files.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/46-target-btn.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/47-handle-overview-block-toggle-click.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/48-open-settings.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/49-minimized-storage-key.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/50-load-minimized-state.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/51-sync-swimlane-group-toggle-ui.js"),
        include_str!("../../../../../../web/assets/bundles/boot/meters.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/52-live-data.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/53-build-live-inbox.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/54-build-live-machines.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/55-render-live-swimlanes.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/56-compute-live-left-sec.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/57-fetch-live.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/58-render-live-tailscale-status.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/59-render-default-fleet-hub-live.js"),
        include_str!("../../../../../../web/assets/bundles/dashboard/60-init.js"),
    ).as_bytes()),
    ("bundles/ux5.css", CSS, include_str!("../../../../../../web/assets/bundles/ux5.css").as_bytes()),
    ("bundles/ux-w2.css", CSS, include_str!("../../../../../../web/assets/bundles/ux-w2.css").as_bytes()),
    ("bundles/w4-controls-suite.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/w4-controls-suite/01-version.js"),
        include_str!("../../../../../../web/assets/bundles/w4-controls-suite/02-name-from-intent.js"),
        include_str!("../../../../../../web/assets/bundles/w4-controls-suite/03-build-pacing-providers.js"),
        include_str!("../../../../../../web/assets/bundles/w4-controls-suite/03b-burn-goals.js"),
        include_str!("../../../../../../web/assets/bundles/w4-controls-suite/04-render-script-run.js"),
    ).as_bytes()),
    ("bundles/token-econ-charts.css", CSS, include_str!("../../../../../../web/assets/bundles/token-econ-charts.css").as_bytes()),
    ("bundles/token-econ-charts.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/token-econ-charts/01-svg-ns.js"),
        include_str!("../../../../../../web/assets/bundles/token-econ-charts/02-token-type-shares.js"),
    ).as_bytes()),
    ("bundles/ux-w2.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/ux-w2/01-fwx-w2-demo.js"),
        include_str!("../../../../../../web/assets/bundles/ux-w2/02-not-card.js"),
        include_str!("../../../../../../web/assets/bundles/ux-w2/03-move-item-to-group.js"),
        include_str!("../../../../../../web/assets/bundles/ux-w2/04-init-desktop-grid.js"),
        include_str!("../../../../../../web/assets/bundles/ux-w2/05-on-applied.js"),
    ).as_bytes()),
    ("bundles/ux5.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/ux5/01-fwx-demo.js"),
        include_str!("../../../../../../web/assets/bundles/ux5/02-init-providers.js"),
    ).as_bytes()),
    ("bundles/ux-w3.css", CSS, include_str!("../../../../../../web/assets/bundles/ux-w3.css").as_bytes()),
    ("bundles/ux-w4.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/ux-w4/01-fwx-w4-demo.js"),
        include_str!("../../../../../../web/assets/bundles/ux-w4/02-t3-sched-label.js"),
        include_str!("../../../../../../web/assets/bundles/ux-w4/03-fws-output-label.js"),
        include_str!("../../../../../../web/assets/bundles/ux-w4/04-fws-build-dialog.js"),
    ).as_bytes()),
    ("bundles/w5.css", CSS, concat!(
        include_str!("../../../../../../web/assets/bundles/w5/01.css"),
        include_str!("../../../../../../web/assets/bundles/w5/02.css"),
    ).as_bytes()),
    ("bundles/rag-visual.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/rag-visual/01-svgns.js"),
        include_str!("../../../../../../web/assets/bundles/rag-visual/02-mount-rag-flow-visual.js"),
        include_str!("../../../../../../web/assets/bundles/rag-visual/03-mount-rag-admin.js"),
        include_str!("../../../../../../web/assets/bundles/rag-visual/04-fw-rag-visual.js"),
    ).as_bytes()),
    ("bundles/w5.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/w5/01-svg-ns.js"),
        include_str!("../../../../../../web/assets/bundles/w5/02-mount-abstract-pulse.js"),
        include_str!("../../../../../../web/assets/bundles/w5/03-parse-translate.js"),
        include_str!("../../../../../../web/assets/bundles/w5/04-make-icon.js"),
        include_str!("../../../../../../web/assets/bundles/w5/05-cfg5.js"),
        include_str!("../../../../../../web/assets/bundles/w5/06-render-flow.js"),
    ).as_bytes()),
    ("bundles/projects-overhaul.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/projects-overhaul/01-storage-key.js"),
        include_str!("../../../../../../web/assets/bundles/projects-overhaul/02-project-live-threads.js"),
        include_str!("../../../../../../web/assets/bundles/projects-overhaul/03-wire-card-events.js"),
        include_str!("../../../../../../web/assets/bundles/projects-overhaul/04-priority-of.js"),
        include_str!("../../../../../../web/assets/bundles/projects-overhaul/05-sort-sel.js"),
    ).as_bytes()),
    ("bundles/ux-polish-wave.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/ux-polish-wave/01-is-safe-media-url.js"),
        include_str!("../../../../../../web/assets/bundles/ux-polish-wave/02-sync-guide-header-state.js"),
    ).as_bytes()),
    ("bundles/thread-inspector.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/thread-inspector/01-body.js"),
        include_str!("../../../../../../web/assets/bundles/thread-inspector/02-render-agent-row.js"),
        include_str!("../../../../../../web/assets/bundles/thread-inspector/03-load-detail.js"),
        include_str!("../../../../../../web/assets/bundles/thread-inspector/04-refresh-orch-subagent-strip.js"),
        include_str!("../../../../../../web/assets/bundles/thread-inspector/05-pin-advanced-bottom.js"),
        include_str!("../../../../../../web/assets/bundles/thread-inspector/06-open-crud-sheet.js"),
        include_str!("../../../../../../web/assets/bundles/thread-inspector/07-find-provider-card.js"),
    ).as_bytes()),
    ("bundles/layout-grid-w6.css", CSS, include_str!("../../../../../../web/assets/bundles/layout-grid-w6.css").as_bytes()),
    ("bundles/import-export.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/import-export/01-check.js"),
        include_str!("../../../../../../web/assets/bundles/import-export/02-field-wrap.js"),
    ).as_bytes()),
    ("bundles/tour.css", CSS, include_str!("../../../../../../web/assets/bundles/tour.css").as_bytes()),
    ("bundles/tour.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/tour/01-copy.js"),
        include_str!("../../../../../../web/assets/bundles/tour/02-open.js"),
        include_str!("../../../../../../web/assets/bundles/tour/03-render-deck.js"),
    ).as_bytes()),
    ("bundles/viz-guide-and-pm-flow.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/viz-guide-and-pm-flow/01-guide-copy.js"),
        include_str!("../../../../../../web/assets/bundles/viz-guide-and-pm-flow/02-render-orbis-flowchart.js"),
    ).as_bytes()),
    ("bundles/main-chat-t3-drawers.js", JS, include_str!("../../../../../../web/assets/bundles/main-chat-t3-drawers.js").as_bytes()),
    ("bundles/ux-polish.css", CSS, include_str!("../../../../../../web/assets/bundles/ux-polish.css").as_bytes()),
    ("bundles/steer-queue.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/steer-queue/01-mode-key.js"),
        include_str!("../../../../../../web/assets/bundles/steer-queue/02-collect.js"),
        include_str!("../../../../../../web/assets/bundles/steer-queue/03-t3-steer-fallback.js"),
    ).as_bytes()),
    ("bundles/fleet-threads.js", JS, include_str!("../../../../../../web/assets/bundles/fleet-threads.js").as_bytes()),
    ("bundles/fleet-mesh.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/fleet-mesh/01-mount-id.js"),
        include_str!("../../../../../../web/assets/bundles/fleet-mesh/02-render.js"),
    ).as_bytes()),
    ("bundles/console-polish.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/console-polish/01-recent-work.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/02-orch-page.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/03-first-scheduled-timestamp-ms.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/04-fw-refresh-appointment.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/05-render-thread-list.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/06-render-subagent-thread-fallback.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/07-ensure-conversation-thread.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/08-upsert-side-chat-bubble.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/09-render-main-console-live-feed.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/10-t3-wake-markup.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/11-fw-reply-t3.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/12-sync-remote-work.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/13-fetch-threads.js"),
        include_str!("../../../../../../web/assets/bundles/console-polish/14-render-workers-tab.js"),
    ).as_bytes()),
    ("bundles/composer-extras.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/composer-extras/01-sidebar.js"),
        include_str!("../../../../../../web/assets/bundles/composer-extras/02-set-inbox-open.js"),
        include_str!("../../../../../../web/assets/bundles/composer-extras/03-finish-swipe-gesture.js"),
    ).as_bytes()),
    ("bundles/wave-de-controls.js", JS, include_str!("../../../../../../web/assets/bundles/wave-de-controls.js").as_bytes()),
    ("bundles/wave-abc-logo.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/01-toast.js"),
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/02-sync-rag-engine-controls.js"),
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/03-bind-context-windows.js"),
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/04-bind-file-visibility.js"),
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/05-write-loop-overrides.js"),
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/06-toggle-loop.js"),
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/07-delete-or-reset-loop-from-editor.js"),
        include_str!("../../../../../../web/assets/bundles/wave-abc-logo/08-pick-first-str.js"),
    ).as_bytes()),
    ("bundles/custom-config.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/custom-config/01-custom-config-storage-key.js"),
        include_str!("../../../../../../web/assets/bundles/custom-config/02-build-form-fields.js"),
        include_str!("../../../../../../web/assets/bundles/custom-config/03-save-active-modal-entry.js"),
    ).as_bytes()),
    ("bundles/auto-mode-pr4-ui.js", JS, include_str!("../../../../../../web/assets/bundles/auto-mode-pr4-ui.js").as_bytes()),
    ("bundles/ui-polish-pass2.css", CSS, concat!(
        include_str!("../../../../../../web/assets/bundles/ui-polish-pass2/01.css"),
        include_str!("../../../../../../web/assets/bundles/ui-polish-pass2/02.css"),
    ).as_bytes()),
    ("bundles/orbis-trace-orbit.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/01-svg-ns.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/02-parse-color-to-rgb.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/03-normalize-trace-snapshot.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/04-compute-stage-world-pos.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/05-class-name.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/06-mode.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/07-stat-parts.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/08-is-selected.js"),
        include_str!("../../../../../../web/assets/bundles/orbis-trace-orbit/09-mounted-by-container.js"),
    ).as_bytes()),
    ("bundles/pass3-orbit-timeline.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/pass3-orbit-timeline/01-fw-pass3-orbit-timeline-wired.js"),
        include_str!("../../../../../../web/assets/bundles/pass3-orbit-timeline/02-prompt-trace-store.js"),
        include_str!("../../../../../../web/assets/bundles/pass3-orbit-timeline/03-render-inline-timeline-into.js"),
        include_str!("../../../../../../web/assets/bundles/pass3-orbit-timeline/04-mount-stage-in-bubble.js"),
        include_str!("../../../../../../web/assets/bundles/pass3-orbit-timeline/05-flush-offline-queue.js"),
    ).as_bytes()),
    ("bundles/tools-mic-attach.css", CSS, include_str!("../../../../../../web/assets/bundles/tools-mic-attach.css").as_bytes()),
    ("bundles/polish-batch.css", CSS, include_str!("../../../../../../web/assets/bundles/polish-batch.css").as_bytes()),
    ("bundles/four-item-micropass.css", CSS, include_str!("../../../../../../web/assets/bundles/four-item-micropass.css").as_bytes()),
    ("bundles/live-wallpaper.css", CSS, include_str!("../../../../../../web/assets/bundles/live-wallpaper.css").as_bytes()),
    ("bundles/live-wallpaper.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/live-wallpaper/01-storage-key.js"),
        include_str!("../../../../../../web/assets/bundles/live-wallpaper/02-render-stage.js"),
    ).as_bytes()),
    ("bundles/unified-settings.css", CSS, include_str!("../../../../../../web/assets/bundles/unified-settings.css").as_bytes()),
    ("bundles/demo-mode.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/demo-mode.css"
    ).as_bytes()),
    ("bundles/network.js", JS, include_str!(
        "../../../../../../web/assets/bundles/network.js"
    ).as_bytes()),
    ("bundles/visible-timers.js", JS, include_str!(
        "../../../../../../web/assets/bundles/visible-timers.js"
    ).as_bytes()),
    ("bundles/press-hold.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/press-hold.css"
    ).as_bytes()),
    ("bundles/press-hold.js", JS, include_str!(
        "../../../../../../web/assets/bundles/press-hold.js"
    ).as_bytes()),
    ("bundles/boot-appearance.js", JS, concat!(
        include_str!("../../../../../../web/assets/bundles/boot/appearance.js"),
        include_str!("../../../../../../web/assets/bundles/boot/start.js"),
        include_str!("../../../../../../web/assets/bundles/boot/meters.js"),
        include_str!("../../../../../../web/assets/bundles/boot/reviews.js"),
        include_str!("../../../../../../web/assets/bundles/boot/quick.js"),
        include_str!("../../../../../../web/assets/bundles/boot/cockpit.js"),
        include_str!("../../../../../../web/assets/bundles/boot/activate.js"),
    ).as_bytes()),
    ("bundles/boot.css", CSS, concat!(
        include_str!("../../../../../../web/assets/bundles/overview-extras.css"),
        include_str!("../../../../../../web/assets/bundles/boot/now.css"),
    ).as_bytes()),
    ("bundles/scale-boot.js", JS, include_str!(
        "../../../../../../web/assets/bundles/scale-boot.js"
    ).as_bytes()),
    ("bundles/scale.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/scale.css"
    ).as_bytes()),
    ("bundles/project-lead.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/project-lead.css"
    ).as_bytes()),
    ("bundles/ai-routing.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/ai-routing.css"
    ).as_bytes()),
    ("bundles/import-export.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/import-export.css"
    ).as_bytes()),
    ("bundles/control-tip.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/control-tip.css"
    ).as_bytes()),
    ("bundles/project-create.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/project-create.css"
    ).as_bytes()),
    ("bundles/default-overview.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/default-overview.css"
    ).as_bytes()),
    ("bundles/orbis-ux-fixes.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/orbis-ux-fixes.css"
    ).as_bytes()),
    ("bundles/safe-attach-menu.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/safe-attach-menu.css"
    ).as_bytes()),
    ("bundles/side-chat.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/side-chat.css"
    ).as_bytes()),
    ("bundles/wave-h-perf.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/wave-h-perf.css"
    ).as_bytes()),
    ("bundles/mobile-composer.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/mobile-composer.css"
    ).as_bytes()),
    ("bundles/message-bubbles.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/message-bubbles.css"
    ).as_bytes()),
    ("bundles/desktop-drawers.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/desktop-drawers.css"
    ).as_bytes()),
    ("bundles/studio.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/studio.css"
    ).as_bytes()),
    ("bundles/reply-disclosure.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/reply-disclosure.css"
    ).as_bytes()),
    ("bundles/environment-profiles.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/environment-profiles.css"
    ).as_bytes()),
    ("bundles/simple-default-vibe.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/simple-default-vibe.css"
    ).as_bytes()),
    ("bundles/perf-p4.css", CSS, include_str!(
        "../../../../../../web/assets/bundles/perf-p4.css"
    ).as_bytes()),
    ("bundles/provider-help.js", JS, include_str!(
        "../../../../../../web/assets/bundles/provider-help.js"
    ).as_bytes()),
    ("bundles/chat-context.js", JS, include_str!(
        "../../../../../../web/assets/bundles/chat-context.js"
    ).as_bytes()),
    ("bundles/add-provider-mode.js", JS, include_str!(
        "../../../../../../web/assets/bundles/add-provider-mode.js"
    ).as_bytes()),
    ("bundles/sub-thread-status.js", JS, include_str!(
        "../../../../../../web/assets/bundles/sub-thread-status.js"
    ).as_bytes()),
    ("bundles/scale-controls.js", JS, include_str!(
        "../../../../../../web/assets/bundles/scale-controls.js"
    ).as_bytes()),
    ("bundles/control-tip.js", JS, include_str!(
        "../../../../../../web/assets/bundles/control-tip.js"
    ).as_bytes()),
    ("bundles/mode-tailored-composer.js", JS, include_str!(
        "../../../../../../web/assets/bundles/mode-tailored-composer.js"
    ).as_bytes()),
    ("bundles/t3-markdown-renderer.js", JS, include_str!(
        "../../../../../../web/assets/bundles/t3-markdown-renderer.js"
    ).as_bytes()),
    ("bundles/main-console-route.js", JS, include_str!(
        "../../../../../../web/assets/bundles/main-console-route.js"
    ).as_bytes()),
    ("bundles/side-chat.js", JS, include_str!(
        "../../../../../../web/assets/bundles/side-chat.js"
    ).as_bytes()),
    ("bundles/server-origins.js", JS, include_str!(
        "../../../../../../web/assets/bundles/server-origins.js"
    ).as_bytes()),
    ("bundles/ui-polish-pass2.js", JS, include_str!(
        "../../../../../../web/assets/bundles/ui-polish-pass2.js"
    ).as_bytes()),
    ("bundles/pass4-phone-polish.js", JS, include_str!(
        "../../../../../../web/assets/bundles/pass4-phone-polish.js"
    ).as_bytes()),
    ("bundles/final-boot-reveal.js", JS, include_str!(
        "../../../../../../web/assets/bundles/final-boot-reveal.js"
    ).as_bytes()),
    ("bundles/message-bubbles.js", JS, include_str!(
        "../../../../../../web/assets/bundles/message-bubbles.js"
    ).as_bytes()),
    ("bundles/pq-tls-settings.js", JS, include_str!(
        "../../../../../../web/assets/bundles/pq-tls-settings.js"
    ).as_bytes()),
    ("bundles/phone-settings.js", JS, include_str!(
        "../../../../../../web/assets/bundles/phone-settings.js"
    ).as_bytes()),
    ("bundles/desktop-drawers-resizer.js", JS, include_str!(
        "../../../../../../web/assets/bundles/desktop-drawers-resizer.js"
    ).as_bytes()),
    ("bundles/polish-batch.js", JS, include_str!(
        "../../../../../../web/assets/bundles/polish-batch.js"
    ).as_bytes()),
    ("bundles/four-item-micropass.js", JS, include_str!(
        "../../../../../../web/assets/bundles/four-item-micropass.js"
    ).as_bytes()),
    ("bundles/kpi-compact-observer.js", JS, include_str!(
        "../../../../../../web/assets/bundles/kpi-compact-observer.js"
    ).as_bytes()),
    ("bundles/studio-wallpaper-controls.js", JS, include_str!(
        "../../../../../../web/assets/bundles/studio-wallpaper-controls.js"
    ).as_bytes()),
    ("bundles/auto-reload-watcher.js", JS, include_str!(
        "../../../../../../web/assets/bundles/auto-reload-watcher.js"
    ).as_bytes()),
    ("bundles/orch-reply-disclosure.js", JS, include_str!(
        "../../../../../../web/assets/bundles/orch-reply-disclosure.js"
    ).as_bytes()),
    ("bundles/user-core-editor.js", JS, include_str!(
        "../../../../../../web/assets/bundles/user-core-editor.js"
    ).as_bytes()),
    ("bundles/environment-profiles.js", JS, include_str!(
        "../../../../../../web/assets/bundles/environment-profiles.js"
    ).as_bytes()),
    ("bundles/settings-search.js", JS, include_str!(
        "../../../../../../web/assets/bundles/settings-search.js"
    ).as_bytes()),
    ("bundles/parallel-lanes.js", JS, include_str!(
        "../../../../../../web/assets/bundles/parallel-lanes.js"
    ).as_bytes()),
];
