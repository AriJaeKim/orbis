      for (let i = placedLabels.length - ONE; i >= ZERO; i -= ONE) {
        const entry = placedLabels[i];
        this._drawLabelPill(ctx, entry.cand, entry.x, entry.y);
      }
    }
  }

  /* ── Singleton Facade & Multi-Instance Registry ──────────────────────── */

  const mountedByContainer = new WeakMap();
  const activeInstances = [];
  let defaultInstance = null;

  function resolveContainer(containerOrSelector) {
    if (!containerOrSelector) return null;
    if (typeof containerOrSelector === "string") {
      return typeof document !== "undefined" ? document.querySelector(containerOrSelector) : null;
    }
    if (typeof containerOrSelector === "object" && containerOrSelector.nodeType === ONE) {
      return containerOrSelector;
    }
    return null;
  }

  function removeInstance(instance) {
    const idx = activeInstances.indexOf(instance);
    if (idx !== -ONE) activeInstances.splice(idx, ONE);
    if (defaultInstance === instance) {
      defaultInstance = activeInstances.length > ZERO ? activeInstances[activeInstances.length - ONE] : null;
    }
  }

  const FwOrbisTraceOrbit = Object.freeze({
    STAGES: STAGE_DEFS,
    NODE_STATUS: NODE_STATUS,
    STATUS_LABELS: STATUS_LABELS,
    CAMERA_CONFIG: CAMERA_CONFIG,
    MODES: MODES,
    VIEWS: VIEWS,
    isOrbitPrimaryMode: isOrbitPrimaryMode,

    mount(container, opts) {
      const el = resolveContainer(container);
      if (!el) {
        throw new Error("FwOrbisTraceOrbit.mount requires a valid DOM container element or selector");
      }
      const existing = mountedByContainer.get(el);
      if (existing) {
        existing.destroy();
        removeInstance(existing);
      }

      const instance = new OrbisTraceOrbitInstance(el, opts);
      mountedByContainer.set(el, instance);
      activeInstances.push(instance);
      defaultInstance = instance;

      return {
        updateTrace: (snapshot) => instance.updateTrace(snapshot),
        ingestEvent: (event) => instance.ingestEvent(event),
        setZoom: (level) => instance.setZoom(level),
        setCameraMode: (mode) => instance.setCameraMode(mode),
        setView: (view) => instance.setView(view, true),
        setSuspended: (value) => {
          instance.suspended = value;
          if (value) instance._stopRaf();
          else instance._scheduleFrame();
        },
        setMode: (mode) => instance.setMode(mode),
        focusNode: (nodeId) => instance.focusNode(nodeId),
        refreshTheme: () => instance.refreshTheme(),
        getState: () => instance.getState(),
        destroy: () => {
          instance.destroy();
          mountedByContainer.delete(el);
          removeInstance(instance);
        }
      };
    },

    updateTrace(traceSnapshot) {
      if (defaultInstance) {
        defaultInstance.updateTrace(traceSnapshot);
      }
    },

    ingestEvent(event) {
      if (defaultInstance) {
        defaultInstance.ingestEvent(event);
      }
    },

    setZoom(level) {
      if (defaultInstance) {
        defaultInstance.setZoom(level);
      }
    },

    destroy(containerOrAll) {
      if (containerOrAll) {
        const el = resolveContainer(containerOrAll);
        const target = el ? mountedByContainer.get(el) : null;
        if (target) {
          target.destroy();
          mountedByContainer.delete(el);
          removeInstance(target);
        }
        return;
      }
      const snapshotList = activeInstances.slice();
      for (let i = ZERO; i < snapshotList.length; i += ONE) {
        const inst = snapshotList[i];
        mountedByContainer.delete(inst.container);
        inst.destroy();
      }
      activeInstances.length = ZERO;
      defaultInstance = null;
    }
  });

  globalScope.FwOrbisTraceOrbit = FwOrbisTraceOrbit;
})(typeof window !== "undefined" ? window : globalThis);
