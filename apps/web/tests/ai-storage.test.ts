import { afterEach, describe, expect, test } from "bun:test";

import {
  aiKeyStorage,
  readAiKey,
  removeAiKey,
  saveAiKey,
} from "../lib/ai-storage";

/**
 * The key never leaves the device, so the only thing worth pinning down is
 * where it lands: the OS credential store inside the shell, local storage in
 * the browser. The screen states which one it got, and that claim is only true
 * if the fallback really is local storage.
 */

type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

const realWindow = globalThis.window;

function fakeWindow(invoke?: Invoke) {
  const store = new Map<string, string>();

  return {
    localStorage: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
      removeItem: (key: string) => void store.delete(key),
    },
    __TAURI_INTERNALS__: invoke ? { invoke } : undefined,
    store,
  };
}

afterEach(() => {
  globalThis.window = realWindow;
});

describe("ai key storage", () => {
  test("the browser has no secure store, so the screen must say it is weaker", () => {
    globalThis.window = fakeWindow() as unknown as Window & typeof globalThis;

    expect(aiKeyStorage()).toBe("local");
  });

  test("the shell reports the secure store", () => {
    globalThis.window = fakeWindow(async () => null) as unknown as Window &
      typeof globalThis;

    expect(aiKeyStorage()).toBe("secure");
  });

  test("the browser keeps the key in local storage", async () => {
    const win = fakeWindow();
    globalThis.window = win as unknown as Window & typeof globalThis;

    await saveAiKey("  sk-test  ");
    expect(win.store.get("nata.aiKey")).toBe("sk-test");
    expect(await readAiKey()).toBe("sk-test");

    await removeAiKey();
    expect(win.store.has("nata.aiKey")).toBe(false);
    expect(await readAiKey()).toBeNull();
  });

  test("an empty key is refused and writes nothing", async () => {
    const win = fakeWindow();
    globalThis.window = win as unknown as Window & typeof globalThis;

    await expect(saveAiKey("   ")).rejects.toThrow();
    expect(win.store.has("nata.aiKey")).toBe(false);
  });

  test("the shell hands the key to the OS store and never to local storage", async () => {
    const calls: Array<[string, Record<string, unknown> | undefined]> = [];
    const win = fakeWindow(async (command, args) => {
      calls.push([command, args]);

      if (command === "ai_key_load") return "sk-secure";

      return null;
    });
    globalThis.window = win as unknown as Window & typeof globalThis;

    await saveAiKey("sk-secure");
    expect(await readAiKey()).toBe("sk-secure");

    expect(calls).toEqual([
      ["ai_key_save", { key: "sk-secure" }],
      ["ai_key_load", undefined],
    ]);
    expect(win.store.has("nata.aiKey")).toBe(false);
  });

  test("an unreadable keyring counts as no key rather than a failure", async () => {
    globalThis.window = fakeWindow(async (command) => {
      if (command === "ai_key_load") throw new Error("keyring unavailable");

      return null;
    }) as unknown as Window & typeof globalThis;

    expect(await readAiKey()).toBeNull();
  });

  test("removing a key that is already gone still succeeds", async () => {
    globalThis.window = fakeWindow(async (command) => {
      if (command === "ai_key_remove") throw new Error("no such entry");

      return null;
    }) as unknown as Window & typeof globalThis;

    await expect(removeAiKey()).resolves.toBeUndefined();
  });
});
