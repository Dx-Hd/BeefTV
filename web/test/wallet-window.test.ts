import { afterEach, expect, test } from "bun:test";
import { launchWalletPage } from "../src/services/wallet-window";

const original = Object.getOwnPropertyDescriptor(globalThis, "window");
afterEach(() => {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
});

function browser(blocked = false) {
    const trail: string[] = [];
    const tab = {
        opener: {} as object | null,
        document: { createElement: () => ({}), head: { appendChild() {} } },
        location: { replace(url: string) { trail.push(url); } },
        close() { trail.push("closed"); },
    };
    Object.defineProperty(globalThis, "window", {
        configurable: true, value: {
            location: new URL("https://work.example.org"),
            open() { trail.push("new"); return blocked ? null : tab; },
        },
    });
    return { trail, tab };
}

const launchUrl = "https://beeftv.app/api/payments/enterprise/topup-launch?trade_no=T1&sig=single";
const order = { tradeNo: "T1", opened: false, launchUrl };

test("opens from the click, clears the opener and never returns a signed checkout link for storage", async () => {
    const { trail, tab } = browser();
    const receipt = await launchWalletPage(false, async () => { trail.push("order"); return order; });
    expect(trail).toEqual(["new", "order", launchUrl]);
    expect(tab.opener).toBeNull();
    expect(receipt).toEqual({ tradeNo: "T1", opened: true });
});

test("keeps the order on a blocked popup, rejects a different origin and closes unused tabs", async () => {
    browser(true);
    expect(await launchWalletPage(false, async () => order)).toMatchObject({ tradeNo: "T1", opened: false });
    const { trail } = browser();
    const blocked = await launchWalletPage(false, async () => ({ ...order, launchUrl: "https://other.example/console/topup" }));
    expect(blocked.opened).toBeFalse();
    expect(blocked).not.toHaveProperty("launchUrl");
    await expect(launchWalletPage(true, async () => { throw new Error("denied"); })).rejects.toThrow("denied");
    expect(trail).toEqual(["new", "closed", "new", "closed"]);
});

test("wallet uses the official account page and a native receipt never opens a second checkout", async () => {
    const { trail } = browser();
    const url = "https://beeftv.app/console/topup";
    expect(await launchWalletPage(true, async () => ({ opened: false, launchUrl: url }))).toEqual({ opened: true });
    expect(await launchWalletPage(false, async () => ({ opened: true }))).toEqual({ opened: true });
    expect(trail).toEqual(["new", url, "new", "closed"]);
});
