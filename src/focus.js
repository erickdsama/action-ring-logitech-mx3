function notify(window) {
    callDBus("@SERVICE@", "/ActionsRing", "org.actionsring.Focus", "Activated",
        window ? String(window.resourceClass) : "",
        window ? String(window.desktopFileName) : "");
}
workspace.windowActivated.connect(notify);
notify(workspace.activeWindow);
