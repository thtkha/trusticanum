import { cp, mkdir } from "node:fs/promises";
import { defineConfig } from "vite";

export default defineConfig({
  base: "./",
  plugins: [{
    name: "bundle-pdf-resources",
    apply: "build",
    async closeBundle() {
      const source = new URL("./node_modules/pdfjs-dist/", import.meta.url);
      const destination = new URL("./dist/pdf-assets/", import.meta.url);
      await mkdir(destination, { recursive: true });
      await Promise.all(["cmaps", "standard_fonts", "wasm", "iccs", "LICENSE"].map(path =>
        cp(new URL(path, source), new URL(path, destination), { recursive: true })
      ));
    },
  }],
});
