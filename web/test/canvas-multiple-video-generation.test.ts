import { expect, test } from "bun:test";

test("multiple video tasks persist the complete plan and isolate unknown receipts", async () => {
    const child = Bun.spawn([process.execPath, "run", "test/fixtures/multiple-video-generation.fixture.ts"], { cwd: import.meta.dir + "/..", stdout: "pipe", stderr: "pipe" });
    const [status, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect({ status, stderr }).toEqual({ status: 0, stderr: "" });
    expect(stdout).toContain("PASS: planned four unique tasks");
}, 15000);
