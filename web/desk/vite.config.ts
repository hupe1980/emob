import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

/** The deskd that answers `/api` while the views are served from source. */
const desk = process.env.EMOB_DESK_API ?? "http://127.0.0.1:9587";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    host: "127.0.0.1",
    // deskd takes a write only from its own origin; here that is this server's proxy. Signing in
    // ends at deskd's own port, and the cookie holds for both.
    proxy: Object.fromEntries(
      ["/api", "/signin", "/signout"].map((path) => [
        path,
        { target: desk, changeOrigin: true, headers: { origin: desk } },
      ]),
    ),
  },
  build: {
    // One script and one stylesheet under fixed names: deskd compiles them in by path.
    modulePreload: false,
    assetsInlineLimit: 0,
    rolldownOptions: {
      output: {
        entryFileNames: "desk/desk.js",
        assetFileNames: (asset) =>
          asset.names.some((name) => name.endsWith(".css")) ? "desk/desk.css" : "desk/[name][extname]",
      },
    },
  },
});
