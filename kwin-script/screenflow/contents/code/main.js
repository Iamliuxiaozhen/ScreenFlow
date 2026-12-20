// ScreenFlow KWin script.
//
// It only reports windows to screenflowd over D-Bus. There is deliberately no logic here:
// KWin's script API changes between releases, so the less this file does, the less can break.
// (KWin's JS engine has no setTimeout/setInterval; all timing lives in the daemon.)

var SERVICE = "dev.screenflow.Daemon1";
var PATH = "/dev/screenflow/Daemon1";
var IFACE = "dev.screenflow.Daemon1";

function str(v) {
    return (v === undefined || v === null) ? "" : String(v);
}

function send(method, payload) {
    callDBus(SERVICE, PATH, IFACE, method, payload);
}

function snap(w) {
    var o = w.output;
    return {
        id: str(w.internalId),
        pid: w.pid,
        cls: str(w.resourceClass),
        desktop: str(w.desktopFileName),
        normal: !!w.normalWindow,
        min: !!w.minimized,
        out_name: o ? str(o.name) : "",
        out_model: o ? str(o.model) : "",
        out_mfr: o ? str(o.manufacturer) : "",
        out_serial: o ? str(o.serialNumber) : ""
    };
}

function sendWindow(w) {
    send("WindowChanged", JSON.stringify(snap(w)));
}

function connectSignal(w, name) {
    try {
        w[name].connect(function () { sendWindow(w); });
    } catch (e) {
        // signal not available in this KWin version
    }
}

function track(w) {
    connectSignal(w, "outputChanged");
    connectSignal(w, "minimizedChanged");
    connectSignal(w, "desktopFileNameChanged");
    connectSignal(w, "windowClassChanged");
}

function resync() {
    var displays = [];
    var screens = workspace.screens;
    for (var i = 0; i < screens.length; i++) {
        var g = screens[i].geometry;
        displays.push({
            name: str(screens[i].name),
            model: str(screens[i].model),
            mfr: str(screens[i].manufacturer),
            serial: str(screens[i].serialNumber),
            x: g ? (g.x | 0) : 0,
            y: g ? (g.y | 0) : 0,
            width: g && g.width > 0 ? (g.width | 0) : 0,
            height: g && g.height > 0 ? (g.height | 0) : 0
        });
    }
    var windows = [];
    var list = workspace.windowList();
    for (var j = 0; j < list.length; j++) {
        windows.push(snap(list[j]));
    }
    send("Resync", JSON.stringify({ displays: displays, windows: windows }));
}

var existing = workspace.windowList();
for (var k = 0; k < existing.length; k++) {
    track(existing[k]);
}

workspace.windowAdded.connect(function (w) {
    track(w);
    sendWindow(w);
});
workspace.windowRemoved.connect(function (w) {
    send("WindowRemoved", str(w.internalId));
});
workspace.windowActivated.connect(function (w) {
    if (w) {
        send("WindowActivated", str(w.internalId));
    }
});
workspace.screensChanged.connect(resync);

resync();
