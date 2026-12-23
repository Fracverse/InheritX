/**
 * Requests authenticated by a wallet signature over `"{timestamp}.{body}"`,
 * as verified by the backend's signature middleware.
 */
import { StrKey } from "@stellar/stellar-sdk";
import { ApiError } from "./client";

export interface WalletSigner {
  address: string;
  /** Resolves to a hex or base64 ed25519 signature. */
  signMessage: (message: string) => Promise<string>;
}

export const API_BASE_URL = process.env.NEXT_PUBLIC_API_URL || "http://localhost:8080";

const REQUEST_TIMEOUT_MS = 30_000;

const toHex = (bytes: Uint8Array) =>
  Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

function signatureToHex(signature: string): string {
  if (/^[0-9a-f]{128}$/i.test(signature)) return signature;
  return toHex(Uint8Array.from(atob(signature), (char) => char.charCodeAt(0)));
}

let lastTimestamp = 0;

/**
 * A signature is accepted once and ed25519 is deterministic, so two requests in
 * the same second need different timestamps.
 */
function nextTimestamp(): number {
  lastTimestamp = Math.max(Math.floor(Date.now() / 1000), lastTimestamp + 1);
  return lastTimestamp;
}

export async function walletHeaders(
  signer: WalletSigner,
  body = "",
): Promise<Record<string, string>> {
  if (!StrKey.isValidEd25519PublicKey(signer.address)) {
    throw new Error("The connected wallet address is not a valid Stellar account.");
  }
  const timestamp = nextTimestamp();
  const signature = await signer.signMessage(`${timestamp}.${body}`);
  return {
    "X-Public-Key": toHex(StrKey.decodeEd25519PublicKey(signer.address)),
    "X-Timestamp": String(timestamp),
    "X-Signature": signatureToHex(signature),
  };
}

export function responseError(status: number, data: unknown): ApiError {
  const message = (data as { error?: unknown } | null)?.error;
  return new ApiError(
    typeof message === "string" && message ? message : `Request failed with status ${status}`,
    status,
    data,
  );
}

/** Never retried: a signed request is single-use. */
export async function walletFetch(
  signer: WalletSigner,
  method: "GET" | "POST" | "PUT" | "DELETE",
  path: string,
  payload?: unknown,
): Promise<Response> {
  const body = payload === undefined ? "" : JSON.stringify(payload);
  const headers = await walletHeaders(signer, body);
  if (body) headers["Content-Type"] = "application/json";

  let timer: ReturnType<typeof setTimeout> | undefined;
  let response: Response;
  try {
    // Raced rather than aborted, like `ApiClient`: jsdom and Node disagree about
    // what an AbortSignal is.
    response = await Promise.race([
      fetch(`${API_BASE_URL}${path}`, {
        method,
        headers,
        body: body || undefined,
        cache: "no-store",
      }),
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new ApiError("The request timed out.", 408)),
          REQUEST_TIMEOUT_MS,
        );
      }),
    ]);
  } catch (cause) {
    if (cause instanceof ApiError) throw cause;
    throw new ApiError(
      "Could not reach the server. Please try again.",
      undefined,
      undefined,
      { cause },
    );
  } finally {
    clearTimeout(timer);
  }
  if (!response.ok) {
    throw responseError(response.status, await response.json().catch(() => null));
  }
  return response;
}
