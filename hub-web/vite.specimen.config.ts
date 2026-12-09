import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { mergeConfig, type UserConfig } from "vite";
import base from "./vite.config";

const root = fileURLToPath(new URL(".", import.meta.url));
const fixtureMedia = `data:image/svg+xml,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360"/>')}`;

// cas-5c55: the second entry. `vite build` writes the app; this build adds
// dist/theme-specimen.html and its chunks beside it, under the same output
// names, so the hub embeds them the way it embeds every other chunk. It is a
// separate build so the app's own chunk layout (app.js, app.css) stays as it is.
export default mergeConfig(base as UserConfig, {
  plugins: [{
    // Keep the test screenshot out of product, but supply a decodable image:
    // ready previews must satisfy the theme probe's naturalWidth > 0 check.
    name: "theme-specimen-fixture-media",
    enforce: "pre",
    resolveId: (source: string) => source.endsWith("e2e/media/evidence.png?url") ? "\0fixture-media" : null,
    load: (id: string) => id === "\0fixture-media" ? `export default ${JSON.stringify(fixtureMedia)};` : null,
  }],
  build: {
    emptyOutDir: false,
    rollupOptions: {
      input: { "theme-specimen": join(root, "theme-specimen.html") },
      output: { entryFileNames: "chunk-theme-specimen-[hash:8].js" },
    },
  },
});
