// The licences of what the build contains, beside the build.
import { readFile, writeFile } from "node:fs/promises";

const packages = ["react", "react-dom", "scheduler", "tailwindcss"];
const notices = await Promise.all(
  packages.map(async (name) => `${name}\n${await readFile(`node_modules/${name}/LICENSE`, "utf8")}`),
);
await writeFile("dist/desk/licenses.txt", notices.join("\n\n"));
