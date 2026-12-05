// The customer's model key. It never leaves the device and is never sent to the
// API, so the server has no key field to store or leak.
//
// In the shell the key lives in the OS credential store (Android Keystore, iOS
// Keychain, the desktop keyring). In the browser there is no such store, so it
// falls back to local storage and the settings screen says that it is weaker.

const LOCAL_KEY = "nata.aiKey";

/** The slice of the Tauri internals this module uses. */
type TauriInternals = {
  invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
};

function tauri(): TauriInternals | null {
  if (typeof window === "undefined") return null;

  const internals = (
    window as { __TAURI_INTERNALS__?: TauriInternals }
  ).__TAURI_INTERNALS__;

  return internals ?? null;
}

/** Which store the key is in, so the screen can state the web build is weaker. */
export function aiKeyStorage(): "secure" | "local" {
  return tauri() ? "secure" : "local";
}

export async function readAiKey(): Promise<string | null> {
  const secure = tauri();

  if (secure) {
    try {
      return await secure.invoke<string | null>("ai_key_load");
    } catch {
      // A keyring that cannot be read is treated as no key, so the screen can
      // ask for one instead of failing to render.
      return null;
    }
  }

  return window.localStorage.getItem(LOCAL_KEY);
}

export async function saveAiKey(key: string): Promise<void> {
  const trimmed = key.trim();

  if (!trimmed) {
    throw new Error("empty key");
  }

  const secure = tauri();

  if (secure) {
    await secure.invoke("ai_key_save", { key: trimmed });
    return;
  }

  window.localStorage.setItem(LOCAL_KEY, trimmed);
}

export async function removeAiKey(): Promise<void> {
  const secure = tauri();

  if (secure) {
    try {
      await secure.invoke("ai_key_remove");
    } catch {
      // Removing a key that is already gone is still a removal.
    }
    return;
  }

  window.localStorage.removeItem(LOCAL_KEY);
}
