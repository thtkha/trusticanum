import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";

export default defineConfig({
  base: "/",
  publicDir: false,
  build: {
    outDir: "dist-team",
    cssCodeSplit: false,
    modulePreload: { polyfill: false },
    rollupOptions: {
      input: fileURLToPath(new URL("./team.html", import.meta.url)),
      output: {
        entryFileNames: "app.js",
        inlineDynamicImports: true,
        assetFileNames: "app[extname]",
      },
    },
  },
});
