import { defineConfig } from "vite";

const isolationHeaders = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp"
};

export default defineConfig({
  server: {
    host: "0.0.0.0",
    headers: isolationHeaders
  },
  preview: {
    host: "0.0.0.0",
    headers: isolationHeaders
  }
});
