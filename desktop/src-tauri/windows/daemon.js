// Windows Script Host (NSIS) and Windows Installer (WiX binary custom actions).
// Keep this ES3-compatible. Only control a process running from this installation.
function running(path) {
    var query = GetObject("winmgmts:root\\cimv2").ExecQuery(
        "SELECT ExecutablePath FROM Win32_Process WHERE Name='fw-daemon.exe'");
    for (var rows = new Enumerator(query); !rows.atEnd(); rows.moveNext()) {
        var exe = rows.item().ExecutablePath;
        if (exe && exe.toLowerCase() === path.toLowerCase()) return true;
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
    while (running(path)) {
        if (new Date().getTime() >= deadline) throw new Error("Daemon still running");
        if (typeof WScript !== "undefined") WScript.Sleep(200);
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
    var path = WScript.Arguments(1);
    if (WScript.Arguments(0) === "stop") WScript.Quit(stopRunning(path) ? 10 : 0);
    control(path, "start");
}
