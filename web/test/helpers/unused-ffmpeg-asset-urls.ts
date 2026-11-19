import type { BunPlugin } from "bun";

// Bun does not resolve Vite's ?url imports through @ffmpeg/core's package exports.
// Opt in only when the fixture never runs FFmpeg. Media tests use Vite to serve the real assets.
export const unusedFFmpegAssetUrls: BunPlugin = {
    name: "unused-ffmpeg-asset-urls",
    setup(builder) {
        const namespace = "unused-ffmpeg-asset-url";
        builder.onResolve({ filter: /^@ffmpeg\/core(?:\/wasm)?\?url$/ }, ({ path }) => ({ path, namespace }));
        builder.onLoad({ filter: /.*/, namespace }, ({ path }) => ({
            loader: "js",
            contents: `throw new Error(${JSON.stringify(`Unexpected FFmpeg asset import in browser fixture: ${path}`)}); export default undefined;`,
        }));
    },
};
