const root = import.meta.dir;
const build = await Bun.build({ entrypoints: [root + '/assistant-team-browser-harness.tsx'], target: 'browser', define: {
  'import.meta.env.DEV': 'false', 'import.meta.env.PROD': 'true', 'import.meta.env.MODE': '"production"',
  'import.meta.env.VITE_CANVAS_LOCAL_MODE': '"true"', 'import.meta.env.VITE_CANVAS_BACKEND_URL': '"/api"', 'process.env.NODE_ENV': '"production"',
}, plugins: [{ name: 'test-source', setup(builder) {
  builder.onResolve({ filter: /^@ffmpeg\/core(?:\/wasm)?\?url$/ }, () => ({ path: 'media-url', namespace: 'assistant-fixture' }));
  builder.onLoad({ filter: /^media-url$/, namespace: 'assistant-fixture' }, () => ({ contents: 'export default "";', loader: 'js' }));
  builder.onResolve({ filter: /^@\/services\/assistant-canvas-save$/ }, () => ({ path: 'save', namespace: 'assistant-fixture' }));
  builder.onLoad({ filter: /^save$/, namespace: 'assistant-fixture' }, () => ({ contents: 'export async function saveCanvasForAssistant() {}', loader: 'js' }));
  builder.onResolve({ filter: /^@\/services\/team-canvas-asset$/ }, () => ({ path: 'team-asset', namespace: 'assistant-fixture' }));
  builder.onLoad({ filter: /^team-asset$/, namespace: 'assistant-fixture' }, () => ({ contents: 'export async function persistTeamCanvasAsset() { throw new Error("not used in this fixture"); }', loader: 'js' }));
  builder.onResolve({ filter: /^@\/components\/model-logo$/ }, () => ({ path: 'logo', namespace: 'assistant-fixture' }));
  builder.onLoad({ filter: /^logo$/, namespace: 'assistant-fixture' }, () => ({ contents: 'export function ModelLogo() { return null; }', loader: 'js' }));
  builder.onResolve({ filter: /^@\// }, args => ({ path: Bun.resolveSync('../../src/' + args.path.slice(2), root) }));
} }] });
if (!build.success) throw new Error(build.logs.join('\n'));
const js = await build.outputs.find(output => output.path.endsWith('.js')).text();
const css = await build.outputs.find(output => output.path.endsWith('.css'))?.text() || '';
process.stdout.write(JSON.stringify({ js, css }));
