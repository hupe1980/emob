# The operator desk

React 19, Vite and Tailwind 4 on the stack's design. [`deskd`](../../services/deskd) compiles in
`dist/` and serves it; the desk talks to `deskd` alone.

```console
just desk-dev     # hot reload against `just dev`, or `just desk-dev <address just demo prints>`
just desk-build   # install, generate the types, build dist/ (commit it)
just desk-check   # types, Biome, design lint, tests, audit, and that dist/ is the build
just demo         # see it on seeded data (rebuilds deskd with the new dist/)
```

| Path | What |
|---|---|
| `src/views/` | one file per workspace |
| `src/ui.tsx`, `src/design/` | the shared parts, icons and tokens; `/ui/gallery` shows them all |
| `src/words.ts` | every word, German and English side by side; a missing one is a type error |
| `src/api/schema.ts` | the types of `/api`, generated from [`desk-api.schema.json`](../../services/deskd/desk-api.schema.json) |
| `src/areas.ts` | the workspaces, their addresses and the grant each needs |

- No dependency beyond `react` and `react-dom`; native elements do the rest.
- A colour, type size or duration is a token; `npm run check` refuses a raw one.
- An address never holds a card number, a customer ID or an agreement.
- Money and energy arrive as decimal strings and are formatted, never calculated.
