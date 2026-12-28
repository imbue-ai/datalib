import vue from "@vitejs/plugin-vue";
import path from "node:path";
import { defineConfig, type Plugin } from "vite";

const HERE = import.meta.dirname;

/// The built page as one file that opens with no server.
function oneFile(): Plugin {
  return {
    name: "one-file",
    enforce: "post",
    generateBundle(_, bundle) {
      const html = bundle["index.html"];
      if (html?.type !== "asset") return;
      let page = String(html.source);
      for (const [name, out] of Object.entries(bundle)) {
        if (out.type === "chunk") {
          // Vite fills this in after us, for chunks this page does not have.
          const code = out.code
            .replace(/__VITE_PRELOAD__\w*/g, "void 0")
            .replace(/<\/script/g, "<\\/script");
          page = page.replace(/<script type="module"[^>]*><\/script>/, "");
          page = page.replace("</body>", () => `<script type="module">${code}</script></body>`);
          delete bundle[name];
        } else if (name.endsWith(".css")) {
          page = page.replace(/<link rel="stylesheet"[^>]*>/, () => `<style>${out.source}</style>`);
          delete bundle[name];
        }
      }
      html.source = page;
    },
  };
}

export default defineConfig({
  root: HERE,
  cacheDir: path.resolve(HERE, "../../node_modules/.vite-gpx-prototype"),
  plugins: [vue(), oneFile()],
  resolve: { alias: { "@": path.resolve(HERE, "../../src") } },
  server: {
    host: "127.0.0.1",
    port: 5188,
    strictPort: true,
    fs: { allow: [path.resolve(HERE, "../..")] },
  },
  build: {
    outDir: process.env.OUT_DIR ?? "dist",
    emptyOutDir: true,
    assetsInlineLimit: 1e8,
    rolldownOptions: { output: { codeSplitting: false } },
  },
});
