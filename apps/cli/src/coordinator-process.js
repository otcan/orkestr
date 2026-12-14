import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";

export function coordinatorOutput(ctx, command, args, options = {}) {
  const result = (ctx.spawnSyncImpl || spawnSync)(command, args, {
    env: ctx.env, encoding: "utf8", timeout: 15_000, stdio: ["ignore", "pipe", "pipe"], ...options,
  });
  if (result.status !== 0) throw new Error(`${command} failed (${result.error?.code || result.signal || result.status})`);
  return result.stdout.trim();
}

export function lockCoordinatorFile(file, ctx) {
  const fd = fs.openSync(file, fs.constants.O_APPEND | fs.constants.O_CREAT | fs.constants.O_WRONLY | fs.constants.O_NOFOLLOW, 0o600);
  try {
    // flock locks the inherited open file description, which the CLI keeps
    // until close. The Python worker uses flock on the same worker.lock file.
    const result = (ctx.spawnSyncImpl || spawnSync)("flock", ["-xn", "-E", "75", "3"], {
      env: ctx.env, stdio: ["ignore", "ignore", "ignore", fd], timeout: 5_000,
    });
    if (result.status === 75) throw new Error(`Coordinator is busy (${file})`);
    if (result.status !== 0) throw new Error(`Could not lock coordinator file (${file})`);
    return fd;
  } catch (error) {
    fs.closeSync(fd);
    throw error;
  }
}

export async function withCoordinatorSignals(ctx, operation) {
  const signals = ["SIGHUP", "SIGINT", "SIGQUIT", "SIGTERM"];
  const source = ctx.coordinatorSignals || process;
  let interruptedBy = null;
  let child;
  let forceExit;
  const forward = (signal) => {
    if (interruptedBy) return;
    interruptedBy = signal;
    if (child) {
      child.kill(signal);
      forceExit = setTimeout(() => child?.kill("SIGKILL"), 5_000);
      forceExit.unref();
    }
  };
  const handlers = signals.map((signal) => [signal, () => forward(signal)]);
  for (const [signal, handler] of handlers) source.on(signal, handler);
  const exitCode = () => interruptedBy ? 128 + os.constants.signals[interruptedBy] : null;
  try {
    return await operation({
      interrupted: () => interruptedBy !== null,
      exitCode,
      run: (command, args, { interactive = false, ...options } = {}) => new Promise((resolve, reject) => {
        if (interactive && interruptedBy) {
          resolve(exitCode());
          return;
        }
        const proc = ctx.spawnImpl(command, args, { env: ctx.env, stdio: "inherit", ...options });
        if (interactive) child = proc;
        const finished = () => {
          if (interactive) child = null;
          clearTimeout(forceExit);
        };
        proc.once("error", (error) => {
          finished();
          reject(error);
        });
        proc.once("exit", (code, signal) => {
          finished();
          resolve((interactive && exitCode()) || (code ?? (signal ? 128 + os.constants.signals[signal] : 1)));
        });
      }),
    });
  } finally {
    for (const [signal, handler] of handlers) source.off(signal, handler);
  }
}
