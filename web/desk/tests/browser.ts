// The desk's own build in the Chrome this machine has, over DevTools, against answers a test gives.
// No package and no download, as in xtask/screenshots.mjs.
import { type ChildProcess, spawn } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { build, type Rolldown } from "vite";

const chrome =
  process.env.CHROME ??
  [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
  ].find(existsSync);
/** Why these tests cannot run here; in CI a missing browser is a failure. */
export const skip = !chrome && !process.env.CI ? "no Chrome: set CHROME" : false;

/** What `/api` answers: a value is a 200, `refuse` any other status, `"lost"` no answer at all. */
type Answer = unknown | Promise<unknown>;
export type Api = (path: string, body: Record<string, unknown>) => Answer;
class Refused {
  readonly status: number;
  readonly code: string;
  readonly at: object;
  constructor(status: number, code: string, at: object) {
    this.status = status;
    this.code = code;
    this.at = at;
  }
}
/** `at` is the field and the reason, where the refusal has them. */
export const refuse = (status: number, code: string, at = {}) => new Refused(status, code, at);
export const lost = "lost";
export type Sent = { method: string; path: string; body: Record<string, unknown> };

export class Browser {
  sent: Sent[] = [];
  #api: Api = () => undefined;
  #server?: Server;
  #chrome?: ChildProcess;
  #profile = mkdtempSync(join(tmpdir(), "emob-desk-"));
  #socket?: WebSocket;
  #session?: string;
  #context?: string;
  #next = 0;
  #waiting = new Map<number, { done: (result: never) => void; failed: (error: Error) => void }>();
  #origin = "";

  async start() {
    const built = (await build({
      root: resolve(import.meta.dirname, ".."),
      logLevel: "silent",
      build: { write: false },
    })) as Rolldown.RolldownOutput;
    const files = new Map(
      built.output.map((file) => [`/${file.fileName}`, file.type === "chunk" ? file.code : file.source]),
    );
    this.#server = createServer(async (request, response) => {
      const path = request.url ?? "/";
      const asset = files.get(path);
      if (asset !== undefined || !/^\/(api\/|signout$)/.test(path)) {
        const type = path.endsWith(".js")
          ? "text/javascript"
          : path.endsWith(".css")
            ? "text/css"
            : "text/html";
        response.setHeader("content-type", type);
        response.end(asset ?? files.get("/index.html"));
        return;
      }
      let text = "";
      for await (const chunk of request) text += chunk;
      const body = text ? JSON.parse(text) : {};
      this.sent.push({ method: request.method ?? "", path, body });
      const answer = await this.#api(path, body);
      // What a proxy says when the desk behind it is gone; a cut connection the browser tries again.
      if (answer === lost) {
        response.statusCode = 502;
        response.end();
        return;
      }
      const refused =
        answer instanceof Refused ? answer : answer === undefined ? refuse(404, "not_found") : null;
      response.statusCode = refused?.status ?? 200;
      response.setHeader("content-type", "application/json");
      response.end(
        JSON.stringify(
          refused ? { code: refused.code, owner: null, field: null, reason: null, ...refused.at } : answer,
        ),
      );
    });
    await new Promise<void>((up) => this.#server?.listen(0, "127.0.0.1", up));
    this.#origin = `http://127.0.0.1:${(this.#server.address() as AddressInfo).port}`;

    if (!chrome) throw new Error("no Chrome found: set CHROME");
    const started = spawn(
      chrome,
      [
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        // As in xtask/screenshots.mjs: CI's runners restrict the namespaces the sandbox needs.
        ...(process.env.CI ? ["--no-sandbox", "--disable-dev-shm-usage"] : []),
        "--remote-debugging-port=0",
        `--user-data-dir=${this.#profile}`,
        "about:blank",
      ],
      { stdio: ["ignore", "ignore", "pipe"] },
    );
    this.#chrome = started;
    const address = await new Promise<string>((found, failed) => {
      let said = "";
      started.stderr?.on("data", (chunk) => {
        said += chunk;
        const at = /DevTools listening on (\S+)/.exec(said)?.[1];
        if (at) found(at);
      });
      started.on("exit", () => failed(new Error(`Chrome did not start: ${said}`)));
    });
    const socket = new WebSocket(address);
    this.#socket = socket;
    await new Promise((open) => socket.addEventListener("open", open, { once: true }));
    socket.addEventListener("message", (event) => {
      const { id, result, error } = JSON.parse(String(event.data));
      const waiting = this.#waiting.get(id);
      this.#waiting.delete(id);
      if (error) waiting?.failed(new Error(error.message));
      else waiting?.done(result as never);
    });
  }

  async stop() {
    this.#socket?.close();
    this.#server?.closeAllConnections();
    this.#server?.close();
    const running = this.#chrome;
    if (running && running.exitCode === null) {
      const gone = new Promise((exit) => running.once("exit", exit));
      running.kill();
      await gone;
    }
    rmSync(this.#profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }

  #send<T>(method: string, params: object = {}, sessionId = this.#session): Promise<T> {
    return new Promise<T>((done, failed) => {
      this.#next += 1;
      this.#waiting.set(this.#next, { done, failed });
      this.#socket?.send(JSON.stringify({ id: this.#next, method, params, sessionId }));
    });
  }

  /** Opens `path` in a browser that remembers nothing, in English. */
  async open(path: string, api: Api) {
    this.#session = undefined;
    // The page of the test before would go on asking.
    if (this.#context) await this.#send("Target.disposeBrowserContext", { browserContextId: this.#context });
    this.sent = [];
    this.#api = api;
    const { browserContextId } = await this.#send<{ browserContextId: string }>(
      "Target.createBrowserContext",
    );
    this.#context = browserContextId;
    const { targetId } = await this.#send<{ targetId: string }>("Target.createTarget", {
      url: "about:blank",
      browserContextId,
    });
    const { sessionId } = await this.#send<{ sessionId: string }>("Target.attachToTarget", {
      targetId,
      flatten: true,
    });
    this.#session = sessionId;
    await this.#send("Page.enable");
    await this.#send("Emulation.setFocusEmulationEnabled", { enabled: true });
    await this.#send("Emulation.setLocaleOverride", { locale: "en-GB" });
    await this.#send("Emulation.setDeviceMetricsOverride", {
      width: 1280,
      height: 800,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await this.#send("Page.addScriptToEvaluateOnNewDocument", {
      source: `
        const named = (e) => (e.getAttribute("aria-label") ?? e.textContent).trim();
        // As a person looks: the open dialog, then the view, then the frame around it.
        window.button = (name) => ["dialog[open] ", "#workspace ", ""]
          .flatMap((place) => [...document.querySelectorAll(place + ":is(button, a, summary)")])
          .find((e) => named(e) === name && e.checkVisibility());
        window.field = (label) => [...document.querySelectorAll("label")]
          .find((e) => e.textContent === label)?.control;`,
    });
    await this.#send("Page.navigate", { url: this.#origin + path });
  }

  async js<T>(expression: string): Promise<T> {
    const { result, exceptionDetails } = await this.#send<{
      result: { value: T };
      exceptionDetails?: { exception?: { description?: string } };
    }>("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (exceptionDetails) throw new Error(`${expression}: ${exceptionDetails.exception?.description}`);
    return result.value;
  }

  /** Waits until `expression` holds; what the page showed instead is the failure. */
  async until(expression: string) {
    for (let i = 0; i < 100; i++) {
      if (await this.js<boolean>(`Boolean(${expression})`).catch(() => false)) return;
      await sleep(30);
    }
    throw new Error(
      `never: ${expression}\n${await this.js("location.href + '\\n' + document.body.innerText")}`,
    );
  }
  sees = (text: string) => this.until(`document.body?.innerText.includes(${JSON.stringify(text)})`);
  text = () => this.js<string>("document.body.innerText");
  path = () => this.js<string>("location.pathname + location.search");

  async click(name: string) {
    const at = `button(${JSON.stringify(name)})`;
    await this.until(`window.button && ${at}`);
    await this.js(`${at}.click()`);
  }
  async type(label: string, text: string) {
    const at = `field(${JSON.stringify(label)})`;
    await this.until(`window.field && ${at}`);
    await this.js(`${at}.focus()`);
    await this.#send("Input.insertText", { text });
  }
  /** A choice as a person makes it: the value and the event React listens to. */
  async choose(label: string, value: string) {
    const at = `field(${JSON.stringify(label)})`;
    await this.until(`window.field && ${at}`);
    await this.js(`${at}.value = ${JSON.stringify(value)}`);
  }
  async key(key: string) {
    const text = key.length === 1 ? key : undefined;
    // A native dialog closes on the key's code, not on its name.
    const windowsVirtualKeyCode = key === "Escape" ? 27 : undefined;
    await this.#send("Input.dispatchKeyEvent", { type: "keyDown", key, text, windowsVirtualKeyCode });
    await this.#send("Input.dispatchKeyEvent", { type: "keyUp", key, windowsVirtualKeyCode });
    // A step to another view is a view transition; give it its time before looking.
    await sleep(150);
  }
}
