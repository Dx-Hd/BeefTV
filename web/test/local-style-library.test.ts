import { expect, test } from "bun:test";
import { persistLocalStyleProfiles, readLocalStyleProfiles } from "@/components/canvas/local-style-library";

test("本机画风写入被浏览器拒绝后仍能读取上次保存的版本", () => {
    const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
    const values = new Map<string, string>();
    let blocked = false;
    try {
        Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
            getItem: (key: string) => values.get(key) || null,
            setItem(key: string, value: string) {
                if (blocked) throw new Error("quota");
                values.set(key, value);
            },
        } });
        const profile = { id: "watercolor", userId: "local", name: "水彩", profileJson: "{}", favorite: false, revision: 1, createdAt: "", updatedAt: "" };
        persistLocalStyleProfiles([profile]);
        expect(readLocalStyleProfiles()).toEqual([profile]);
        blocked = true;
        expect(() => persistLocalStyleProfiles([])).toThrow("未保存");
        expect(readLocalStyleProfiles()).toEqual([profile]);
    } finally {
        if (previous) Object.defineProperty(globalThis, "localStorage", previous);
        else Reflect.deleteProperty(globalThis, "localStorage");
    }
});
