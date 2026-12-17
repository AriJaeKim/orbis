"""Keep Orbis's Windows child job alive until its own Colibri supervisor exits."""
from pathlib import Path
import sys


def main():
    import _winapi

    # The command runs in the validated Fleet Watch home, in isolated mode.
    tools = Path.cwd() / "tools"
    sys.path.append(str(tools))
    import qwen4_local_warm_server as manager

    if Path(manager.__file__) != tools / "qwen4_local_warm_server.py":
        raise RuntimeError("Unexpected local manager location")
    if manager.MODEL != sys.argv[1] or manager.PORT != 8096:
        raise RuntimeError("Incompatible local Colibri profile")
    started = manager.start()
    if started["status"] != "started":
        # A concurrent external launch won the port. Never adopt its process.
        return
    pid = started["pid"]
    swap = manager.swap
    root = manager.LOCK_ROOT
    # Pin the process through the identity check and wait. The job is the only
    # authority used for Stop, so a replacement can never be killed by PID.
    synchronize = 0x00100000
    handle = _winapi.OpenProcess(synchronize, False, pid)
    try:
        owner = swap.qwen_owner(root)
        row = swap.qwen_process(owner, swap.processes()) if owner else None
        if not row or row["ProcessId"] != pid or owner["backend"] != "colibri":
            raise RuntimeError("Colibri owner changed during startup")
        _winapi.WaitForSingleObject(handle, _winapi.INFINITE)
    finally:
        _winapi.CloseHandle(handle)


if __name__ == "__main__":
    main()
