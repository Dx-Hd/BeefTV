const accountSessionMarker = "dxtv-account-session";

export function markAccountSession(active: boolean) {
    try {
        if (active) localStorage.setItem(accountSessionMarker, "1");
        else localStorage.removeItem(accountSessionMarker);
    } catch { /* Browser storage may be disabled. */ }
}

export function hasAccountSession() {
    try { return localStorage.getItem(accountSessionMarker) === "1"; }
    catch { return false; }
}