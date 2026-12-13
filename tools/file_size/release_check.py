"""Priority 1. Validate the actual merge tree against both parents."""
from . import diff_check, waivers
from .constants import PACKAGE, RELEASE_FILES, require
from .state import advisory


def controls(tree):
    return {p: v for p, v in tree.entries.items() if p.startswith(PACKAGE) or p in RELEASE_FILES}


def reconcile(dev, main, origins):
    for identity in main.retired:
        require(identity in dev.retired, f"{identity}: retired lineage lost")
    dev_ids = dev.identities()
    for old, entry in main.files.items():
        identity = entry["lineage_id"]
        require(identity in dev_ids or identity in dev.retired, f"{old}: lost lineage")
    for name, entry in dev.files.items():
        old = origins.get(name, name)
        if old in main.caps:
            require(old in main.files, f"{name}: resurrected baseline")
            previous = main.files[old]
            require(previous["lineage_id"] == entry["lineage_id"]
                    and previous["initial_lines"] == entry["initial_lines"], "changed identity")
            require(previous["mode"] != "strict" or entry["mode"] == "strict",
                    f"{name}: strict downgrade")
    destinations = {v: k for k, v in origins.items()}
    dev_retired = dev.retired_paths()
    for identity, last in main.retired_paths().items():
        if last in main.history:
            target = destinations.get(last, dev.retired[identity])
            if target in dev.retired.values():
                require(dev_retired.get(identity) == target, f"{last}: conflicting retired owner")
            destinations[last] = target
    for old, history in main.history.items():
        name = destinations.get(old, old)
        if old in main.files and old not in destinations:
            identity = main.files[old]["lineage_id"]
            name = dev_ids.get(identity, dev.retired.get(identity, name))
        events = iter(dev.history.get(name, []))
        require(all(event in events for event in history), f"{old}: erased main history")


def release(dev, main, candidate, now, *, main_has_state=True):
    require(controls(dev.tree) == controls(candidate.tree), "release control/state mismatch")
    dev_names = candidate.tree.renames_from(dev.tree)
    main_names = candidate.tree.renames_from(main.tree)
    if main_has_state:
        identities = main.identities()
        for name, entry in dev.files.items():
            old = identities.get(entry["lineage_id"])
            if old:
                require(main_names.get(name, old) == old, f"{name}: conflicting rename")
                main_names[name] = old
        reconcile(dev, main, main_names)
    diff_check.compare(dev, candidate, dev_names, (main, main_names))
    for name in dev.files:
        require(name in candidate.caps and candidate.lines[name] > candidate.caps[name],
                f"{name}: reconcile deleted or compliant baseline on dev")
    for name, cap in candidate.caps.items():
        lines = candidate.lines[name]
        entry = dev.files.get(name)
        if not entry or cap < dev.caps[name]:
            require(lines <= cap, f"{name}: release exceeds category cap {cap}")
            continue
        tip = dev.lines[name]
        if entry["mode"] == "advisory":
            advisory(entry, name, lines, tip, now)
            continue
        history = dev.history.get(name, [])
        require(not history or lines >= waivers.minimum(history, float("inf")),
                f"{name}: missing release ratchet")
        # Snapshot.effective is the ratcheted base, before any waiver.
        extra = waivers.allowance(dev.active.get(name), now)
        dev_base = dev.effective(name)
        limit = dev_base + extra
        old = main_names.get(name, name)
        if main.files.get(old, {}).get("mode") == "strict":
            main_extra = waivers.allowance(main.active.get(old), now)
            main_base = main.effective(old)
            # A dev grant cannot lift a tighter main ratchet. An active main
            # grant also imposes its own ceiling, even when the bases match.
            if main_base < dev_base or main_extra:
                limit = min(limit, main_base + main_extra)
        if lines > limit:
            expired = history and not extra and waivers.minimum(history, tip) < tip
            require(expired and lines <= min(tip, main.lines.get(old, 0)),
                    f"{name}: release exceeds strict ceiling {limit}")
            print(f"warning: {name}: existing waiver debt on both parents")
