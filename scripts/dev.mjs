#!/usr/bin/env node
// Start a fresh workspace or resume an archived session with its database and queue.
import { spawn, spawnSync } from "node:child_process";
import { mkdir, open, readFile, realpath, stat } from "node:fs/promises";
import { createConnection, createServer } from "node:net";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { parseArgs } from "node:util";

const root = fileURLToPath(new URL("../", import.meta.url));
const enginePort = process.env.ENGINE_PORT ?? "4000";
const apiPort = process.env.API_PORT ?? "3000";
const webPort = process.env.WEB_PORT ?? "5173";
const { values: flags } = parseArgs({
  options: {
    archive: { type: "boolean", default: false },
    seed: { type: "boolean", default: false },
    resume: { type: "string" },
  },
});
const archive = flags.archive || flags.resume !== undefined;
const children = [];
const handles = [];
let stopping = false;
function signal(child, name) {
  try {
    if (process.platform !== "win32") process.kill(-child.pid, name);
    else child.kill(name);
  } catch {
    /* Already stopped. */
  }
}
function stop(code = 0) {
  if (stopping) return;
  stopping = true;
  for (const child of children) signal(child, "SIGTERM");
  const timer = setTimeout(() => {
    for (const child of children) signal(child, "SIGKILL");
    process.exit(code);
  }, 3000);
  timer.unref();
  Promise.all(
    children.map((child) =>
      child.exitCode !== null || child.signalCode !== null
        ? Promise.resolve()
        : new Promise((resolve) => child.once("exit", resolve)),
    ),
  ).then(async () => {
    for (const handle of handles) await handle.close();
    process.exit(code);
  });
}
process.on("SIGINT", () => stop());
process.on("SIGTERM", () => stop());

async function available(port) {
  await new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", () =>
      reject(
        new Error(
          `Port ${port} is in use. Stop the existing service or override ENGINE_PORT / API_PORT / WEB_PORT.`,
        ),
      ),
    );
    server.listen(Number(port), "127.0.0.1", () => server.close(resolve));
  });
}
async function waitFor(check, label, timeout = 30000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    if (stopping) throw new Error("A service exited during startup.");
    try {
      if (await check()) return;
    } catch {
      /* Wait for startup. */
    }
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error(`Timed out waiting for ${label}. See the session logs.`);
}
function command(binary, args) {
  const result = spawnSync(binary, args, { cwd: root, stdio: "inherit" });
  if (result.error || result.status !== 0)
    throw result.error ?? new Error(`${binary} exited with ${result.status}`);
}
try {
  let session;
  let directory;
  if (flags.resume !== undefined) {
    if (!flags.resume)
      throw new Error("--resume requires a session ID or session directory.");
    const requested = flags.resume.startsWith("web-")
      ? path.join(root, ".local", flags.resume)
      : path.resolve(root, flags.resume);
    directory = await realpath(requested);
    const local = await realpath(path.join(root, ".local"));
    session = path.basename(directory);
    if (
      path.dirname(directory) !== local ||
      !/^web-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(session)
    )
      throw new Error(
        "Resume requires a web session directory directly inside this project's .local directory.",
      );
    for (const filename of ["db.sqlite", "archive/archive.catalog"]) {
      try {
        if (!(await stat(path.join(directory, filename))).isFile())
          throw new Error();
      } catch {
        throw new Error(
          `Cannot resume: ${filename} is missing. Choose a session started with --archive.`,
        );
      }
    }
  } else {
    session = `web-${randomUUID()}`;
    directory = path.join(root, ".local", session);
  }
  if (new Set([enginePort, apiPort, webPort]).size !== 3)
    throw new Error("Engine, API, and web ports must be different.");
  for (const port of [enginePort, apiPort, webPort]) await available(port);
  if (flags.resume !== undefined) {
    console.log(
      `Resuming ${session}. Allowing 10 seconds for the previous archive owner's heartbeat to expire.`,
    );
    await new Promise((resolve) => setTimeout(resolve, 10100));
    if (flags.seed)
      console.log(
        "Skipping --seed while resuming; existing orders will be restored.",
      );
  }
  command("cargo", ["build", "--workspace", "--locked"]);
  command("docker", ["compose", "up", "-d"]);
  await waitFor(
    async () =>
      (
        await fetch("http://127.0.0.1:15672/api/overview", {
          headers: {
            Authorization: `Basic ${Buffer.from("admin:pass").toString("base64")}`,
          },
          signal: AbortSignal.timeout(1000),
        })
      ).ok,
    "RabbitMQ",
  );
  if (flags.resume === undefined) await mkdir(directory, { recursive: true });
  const env = {
    ...process.env,
    APP_AMQP__CHANNEL: session,
    APP_AMQP__CONSUMER_TAG: session,
    APP_AMQP__HOST: "127.0.0.1",
    APP_AMQP__PORT: "5672",
    APP_AMQP__USERNAME: "admin",
    APP_AMQP__PASSWORD: "pass",
    APP_DATABASE__FILE: path.join(directory, "db.sqlite"),
  };
  const archiveEnv = archive
    ? {
        APP_APPLICATION__ARCHIVE__ENABLED: "true",
        APP_APPLICATION__ARCHIVE__DIRECTORY: path.join(directory, "archive"),
        APP_APPLICATION__ARCHIVE__MAX_BATCH_SIZE: "16",
        APP_APPLICATION__ARCHIVE__MAX_BATCH_DELAY_US: "0",
      }
    : {};
  console.log(`\nSession data and logs: ${directory}`);
  if (archive)
    console.log(
      `Archive: ${archiveEnv.APP_APPLICATION__ARCHIVE__DIRECTORY} (group commit: up to 16 commands, no collection delay)`,
    );
  let engineLogOffset = 0;
  for (const [service, extra] of [
    ["engine", { APP_APPLICATION__PORT: enginePort, ...archiveEnv }],
    ["message-persistor", {}],
    [
      "api-gateway",
      { APP_APPLICATION__PORT: apiPort, APP_ENGINE__PORT: enginePort },
    ],
  ]) {
    const log = await open(
      path.join(directory, `${service}.log`),
      flags.resume === undefined ? "w" : "a",
    );
    handles.push(log);
    if (service === "engine") engineLogOffset = (await log.stat()).size;
    await log.write(`\n--- Dev startup ${new Date().toISOString()} ---\n`);
    const child = spawn(path.join(root, "target/debug", service), {
      cwd: root,
      env: { ...env, ...extra },
      detached: process.platform !== "win32",
      stdio: ["ignore", log.fd, log.fd],
    });
    children.push(child);
    child.on("error", (error) => {
      console.error(error);
      stop(1);
    });
    child.on("exit", (code) => {
      if (!stopping) {
        console.error(`${service} stopped (${code}). See ${directory}`);
        stop(1);
      }
    });
    if (service === "engine") {
      // Acquire archive ownership before starting consumers of the existing queue.
      await waitFor(
        () =>
          new Promise((resolve) => {
            const socket = createConnection({
              host: "127.0.0.1",
              port: Number(enginePort),
            });
            socket.setTimeout(1000);
            socket.once("connect", () => {
              socket.destroy();
              resolve(true);
            });
            socket.once("error", () => {
              socket.destroy();
              resolve(false);
            });
            socket.once("timeout", () => {
              socket.destroy();
              resolve(false);
            });
          }),
        "engine startup and archive replay",
      );
    }
  }
  if (archive) {
    const log = (await readFile(path.join(directory, "engine.log")))
      .subarray(engineLogOffset)
      .toString();
    const restored = log.match(/restored archive at command sequence (\d+)/);
    console.log(
      restored
        ? `Archive replay complete: restored command sequence ${restored[1]}.`
        : `Archive startup complete. See ${path.join(directory, "engine.log")}.`,
    );
    console.log(`Resume after stopping: npm run dev -- --resume ${session}`);
  }
  await waitFor(async () => {
    const response = await fetch(`http://127.0.0.1:${apiPort}/market`, {
      signal: AbortSignal.timeout(1000),
    });
    return response.ok && (await response.json()).status === "live";
  }, "the market feed");
  // An explicit demo flag places real simulated orders through the HTTP gateway.
  if (flags.seed && flags.resume === undefined) {
    for (let level = 0; level < 12; level++) {
      for (const side of [1, 2]) {
        const response = await fetch(`http://127.0.0.1:${apiPort}/orders`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            user_id: String(100 + level),
            side,
            price: String(
              side === 1 ? 6542000 - level * 2500 : 6544500 + level * 2500,
            ),
            quantity: String(5000000 + ((level * 7 + side * 3) % 11) * 1000000),
            base_currency: "BTC",
            quote_currency: "USD",
          }),
        });
        if (response.status !== 202)
          throw new Error("Could not seed demo liquidity.");
      }
    }
    const response = await fetch(`http://127.0.0.1:${apiPort}/orders`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        user_id: "1",
        side: 1,
        price: "6544500",
        quantity: "1000000",
        base_currency: "BTC",
        quote_currency: "USD",
      }),
    });
    if (response.status !== 202) throw new Error("Could not seed a demo fill.");
    console.log(
      "Placed 24 resting orders and a crossing buy through the real HTTP API.",
    );
  }
  const web = spawn(
    "npm",
    [
      "run",
      "dev",
      "--workspace",
      "web",
      "--",
      "--port",
      webPort,
      "--strictPort",
    ],
    {
      cwd: root,
      env: { ...process.env, API_URL: `http://127.0.0.1:${apiPort}` },
      detached: process.platform !== "win32",
      stdio: "inherit",
    },
  );
  children.push(web);
  web.on("error", (error) => {
    console.error(error);
    stop(1);
  });
  web.on("exit", (code) => {
    if (!stopping) stop(code ?? 1);
  });
  console.log(
    `\nTrading workspace: http://127.0.0.1:${webPort}\nCtrl-C stops the services. RabbitMQ and session data are retained.\n`,
  );
} catch (error) {
  console.error(error.message);
  stop(1);
}
