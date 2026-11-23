import { readFileSync } from "node:fs";
import { join } from "node:path";
import { createModelChannel, defaultConfig } from "@/stores/use-config-store";

const outdir = process.env.ACCOUNT_SIDEBAR_FIXTURE_DIR;
if (!outdir) throw new Error("An isolated fixture output directory is required");
const version = readFileSync(new URL("../../../VERSION", import.meta.url), "utf8").trim();
const build = await Bun.build({
    entrypoints: [join(import.meta.dir, "account-sidebar-harness.tsx")],
    outdir,
    target: "browser",
    define: {
        __APP_VERSION__: JSON.stringify(version),
        "import.meta.env.DEV": "false",
        "import.meta.env.PROD": "true",
        "import.meta.env.MODE": '"production"',
        "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"',
        "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
        "process.env.NODE_ENV": '"production"',
    },
    plugins: [{
        name: "source",
        setup(builder) {
            const sourceDir = join(import.meta.dir, "../../src");
            builder.onResolve({ filter: /\?url$/ }, (args) => ({ path: args.path, namespace: "test-url" }));
            builder.onLoad({ filter: /.*/, namespace: "test-url" }, () => ({ contents: 'export default "";', loader: "js" }));
            builder.onResolve({ filter: /^@\/.*\?raw$/ }, (args) => ({ path: Bun.resolveSync(join(sourceDir, args.path.slice(2, -4)), sourceDir), namespace: "test-raw" }));
            builder.onLoad({ filter: /.*/, namespace: "test-raw" }, async (args) => ({ contents: `export default ${JSON.stringify(await Bun.file(args.path).text())};`, loader: "js" }));
            builder.onResolve({ filter: /^@\/components\/model-logo$/ }, () => ({ path: "model-logo", namespace: "test-icons" }));
            builder.onLoad({ filter: /.*/, namespace: "test-icons" }, () => ({ contents: "export function ModelLogo() { return null; }", loader: "js" }));
            builder.onResolve({ filter: /^@\// }, (args) => ({ path: Bun.resolveSync(join(sourceDir, args.path.slice(2)), sourceDir) }));
        },
    }],
});
if (!build.success) throw new Error(build.logs.join("\n"));
const config = {
    ...defaultConfig,
    channels: [createModelChannel({ id: "beeftv", pinned: true, enabled: true, models: ["gpt-6-astra"], modelProfiles: [{ model: "gpt-6-astra", capability: "text", protocol: "chat-completion" }] })],
};
await Bun.write(join(outdir, "model-config.json"), JSON.stringify(config));
