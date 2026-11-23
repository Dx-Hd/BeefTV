import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { describe, expect, test } from "bun:test";

const source = readFileSync(resolve(import.meta.dir, "../src/pages/canvas/use-canvas-generation.ts"), "utf8");

describe("local canvas generation recovery", () => {
    test("reconciles persisted task IDs in local workspaces after page reload", () => {
        const start = source.indexOf("const coordinator = recoveryCoordinatorRef.current!");
        const end = source.indexOf("\n    }, [", start);
        expect(start).toBeGreaterThan(-1);
        expect(end).toBeGreaterThan(start);
        const recoveryEffect = source.slice(start, end);

        expect(recoveryEffect).toMatch(/if \(!projectLoaded\b/);
        expect(recoveryEffect).not.toMatch(/\blocalMode\b/);
        expect(recoveryEffect).toContain("recoverInterruptedGenerationTasks(");
    });

    test("only marks orphaned local loads interrupted when they have no task to reconcile", () => {
        const start = source.indexOf("// 本地任务同样持久化在任务表中");
        const end = source.indexOf("}, [localMode, projectLoaded, setNodes]);", start);
        const interruptedFallback = source.slice(start, end);

        expect(interruptedFallback).toContain("metadata.taskId");
    });
});
