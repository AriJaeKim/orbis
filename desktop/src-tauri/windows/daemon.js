// Windows Script Host (NSIS) and Windows Installer (WiX binary custom actions).
// Keep this ES3-compatible. Only control a process running from this installation.
function normalized(path) {
    return path.toLowerCase().replace(/\\+/g, "\\");
}

function running(path) {
    var query = GetObject("winmgmts:root\\cimv2").ExecQuery(
        "SELECT ExecutablePath FROM Win32_Process WHERE Name='fw-daemon.exe'");
    for (var rows = new Enumerator(query); !rows.atEnd(); rows.moveNext()) {
        var exe = rows.item().ExecutablePath;
        if (exe && normalized(exe) === normalized(path)) return true;
    }
    return false;
}

function control(path, action) {
    // WScript.Shell.Run expands environment variables, even inside quotes.
    if (/[%"]/.test(path)) throw new Error("Unsupported install path");
    var command = '"' + path + '" --' + action + ' --json';
    if (new ActiveXObject("WScript.Shell").Run(command, 0, true) !== 0)
        throw new Error("Daemon " + action + " failed");
}

function stopRunning(path) {
    if (!running(path)) return false;
    control(path, "stop");
    var deadline = new Date().getTime() + 15000;
    var events;
    while (running(path)) {
        if (new Date().getTime() >= deadline) throw new Error("Daemon still running");
        if (typeof WScript !== "undefined") {
            WScript.Sleep(200);
        } else {
            // MSI has no WScript.Sleep. Block on WMI, then recheck the exact path.
            if (!events) events = GetObject("winmgmts:root\\cimv2").ExecNotificationQuery(
                "SELECT * FROM __InstanceDeletionEvent WITHIN 1 " +
                "WHERE TargetInstance ISA 'Win32_Process' AND TargetInstance.Name='fw-daemon.exe'");
            try {
                events.NextEvent(250);
            } catch (error) {
                if ((error.number >>> 0) !== 0x80043001) throw error; // wbemErrTimedout
            }
        }
    }
    return true;
}

function msiStop() {
    if (stopRunning(Session.Property("INSTALLDIR") + "fw-daemon.exe"))
        Session.Property("OrbisRestart") = "1";
    return 1;
}

function msiStart() {
    control(Session.Property("INSTALLDIR") + "fw-daemon.exe", "start");
    return 1;
}

if (typeof WScript !== "undefined") {
    try {
        var path = WScript.Arguments(1);
        if (WScript.Arguments(0) === "stop") WScript.Quit(stopRunning(path) ? 10 : 0);
        else control(path, "start");
    } catch (error) {
        WScript.Quit(1);
    }
}
