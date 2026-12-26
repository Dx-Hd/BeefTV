type Launch = { opened: boolean; openError?: string; launchUrl?: string };

function checkedAddress(raw: string, wallet: boolean) {
    const url = new URL(raw);
    const local = ["localhost", "127.0.0.1", "[::1]", "enterprise.localhost"];
    const preview = local.includes(window.location.hostname) && local.includes(url.hostname)
        && ["http:", "https:"].includes(url.protocol);
    const allowedPath = wallet
        ? url.pathname === "/console/topup" && !url.search
        : url.pathname === "/api/payments/enterprise/topup-launch" || (preview && url.pathname === "/api/preview/checkout");
    if (url.username || url.password || url.hash || !allowedPath || (!preview && url.origin !== "https://beeftv.app")) {
        throw new Error("收银台地址校验失败");
    }
    return url.href;
}

// 在点击事件里取得窗口，凭据只随 API 请求发送。一次性付款链接不能进入订单缓存。
export async function launchWalletPage<T extends Launch>(wallet: boolean, request: () => Promise<T>): Promise<Omit<T, "launchUrl">> {
    let tab: Window | null = null;
    if (typeof window !== "undefined" && window.location.protocol !== "wails:" && !window.go?.main?.DesktopApp) {
        try {
            tab = window.open("about:blank", "_blank");
            if (tab) {
                tab.opener = null;
                const policy = tab.document.createElement("meta");
                policy.name = "referrer";
                policy.content = "no-referrer";
                tab.document.head.appendChild(policy);
            }
        } catch {
            tab?.close();
            tab = null;
        }
    }
    try {
        const { launchUrl, ...receipt } = await request();
        if (receipt.opened) return receipt;
        if (launchUrl && tab && !tab.closed) {
            try {
                tab.location.replace(checkedAddress(launchUrl, wallet));
                receipt.opened = true;
                tab = null;
                return receipt;
            } catch {
                receipt.openError = "收银台地址不可信或浏览器未能打开页面，请核对原订单";
            }
        }
        receipt.openError ||= "请允许此站点打开弹窗后重试";
        if (wallet) throw new Error(receipt.openError);
        return receipt;
    } finally {
        tab?.close();
    }
}
