import path from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  build: {
    rollupOptions: {
      output: {
        manualChunks: {
          markdown: ["react-markdown", "remark-gfm", "remark-cjk-friendly", "remend"],
          timeline: ["./src/components/stage/TimelineStream.tsx"],
        },
      },
    },
  },
  resolve: {
    alias: {
      "@": path.resolve(__dirname, "./src"),
    },
  },
  server: {
    host: process.env.HARN_VITE_HOST ?? "127.0.0.1",
    port: 5173,
    strictPort: false,
    proxy: {
      "/ws": {
        target: process.env.HARN_WS_TARGET ?? "http://127.0.0.1:4869",
        ws: true,
        changeOrigin: false,
      },
    },
  },
});
