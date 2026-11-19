import { resolve } from "node:path";

const output = process.argv[2];
if (!output) throw new Error("missing temporary bundle path");
const root = resolve(import.meta.dir, "../../src");
const result = await Bun.build({
    entrypoints: [resolve(import.meta.dir, "team-transcription-harness.tsx")],
    target: "browser",
    format: "esm",
    define: {
        "import.meta.env.DEV": "false",
        "import.meta.env.PROD": "true",
        "import.meta.env.MODE": '"production"',
        "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"',
        "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
        "process.env.NODE_ENV": '"production"',
    },
    plugins: [{
        name: "transcription-fixture",
        setup(builder) {
            builder.onResolve({ filter: /^@ffmpeg\/core(?:\/wasm)?\?url$/ }, (args) => ({ path: args.path, namespace: "ffmpeg-fixture" }));
            builder.onLoad({ filter: /.*/, namespace: "ffmpeg-fixture" }, () => ({ contents: "export default '';", loader: "js" }));
            builder.onResolve({ filter: /^@\// }, (args) => {
                if (args.path === "@/services/local-workspace-repository" && /team-canvas-transcription\.ts$/.test(args.importer)) return { path: args.path, namespace: "fixture" };
                return { path: Bun.resolveSync(`./${args.path.slice(2)}`, root) };
            });
            builder.onLoad({ filter: /.*/, namespace: "fixture" }, () => ({ contents: "export const hasUnconfirmedCanvasEdits = () => false;", loader: "js" }));
            builder.onLoad({ filter: /\.(css|svg|png|jpe?g|gif|webp|woff2?)$/ }, () => ({ contents: "export default ''", loader: "js" }));
        },
    }],
});
if (!result.success) throw new Error(result.logs.join("\n"));
const script = result.outputs.find((item) => item.path.endsWith(".js"));
if (!script) throw new Error("missing temporary bundle");
await Bun.write(output, await script.text());
