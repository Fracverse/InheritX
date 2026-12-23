/**
 * Requests authenticated by a wallet signature over "{timestamp}.{body}".
 *
 * The backend accepts each signature once and ed25519 is deterministic, so two
 * identical requests in the same second would be refused as a replay. Signing
 * goes through one queue that never reuses a timestamp; that also keeps wallets
 * from having to show two approval prompts at once.
 */
import { StrKey } from "@stellar/stellar-sdk";
import { ApiError, apiClient } from "./client";

export interface WalletSigner {
  address: string;
  signMessage: (message: string) => Promise<string>;
}

type Method = "GET" | "POST" | "PUT" | "DELETE";

let lastTimestamp = 0;
let signing: Promise<unknown> = Promise.resolve();

const toHex = (bytes: Uint8Array) =>
  Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

/** Wallets return base64 (SEP-53) or hex; the backend only reads hex. */
export function signatureToHex(signature: string): string {
  if (/^[0-9a-f]{128}$/i.test(signature)) return signature;
  return toHex(Uint8Array.from(atob(signature), (char) => char.charCodeAt(0)));
}

function signedHeaders(
  signer: WalletSigner,
  body: string,
): Promise<Record<string, string>> {
  const next = signing.then(async () => {
    const timestamp = Math.max(Math.floor(Date.now() / 1000), lastTimestamp + 1);
    lastTimestamp = timestamp;
    const signature = await signer.signMessage(`${timestamp}.${body}`);
    return {
      ...(body ? { "Content-Type": "application/json" } : {}),
      "X-Public-Key": toHex(StrKey.decodeEd25519PublicKey(signer.address)),
      "X-Timestamp": String(timestamp),
      "X-Signature": signatureToHex(signature),
    };
  });
  signing = next.catch(() => undefined);
  return next;
}

function failure(status: number, body: unknown): ApiError {
  const message = (body as { error?: unknown } | null)?.error;
  return new ApiError(
    typeof message === "string" ? message : `Request failed (${status}).`,
    status,
    body,
  );
}

/** Never retried: a signed request is single-use. */
export async function walletFetch(
  signer: WalletSigner,
  method: Method,
  path: string,
  payload?: unknown,
): Promise<Response> {
  const body = payload === undefined ? "" : JSON.stringify(payload);
  const headers = await signedHeaders(signer, body);
  const response = await fetch(`${apiClient.getBaseUrl()}${path}`, {
    method,
    headers,
    ...(body ? { body } : {}),
  });
  if (!response.ok)
    throw failure(response.status, await response.json().catch(() => null));
  return response;
}

export async function walletRequest<T>(
  signer: WalletSigner,
  method: Method,
  path: string,
  payload?: unknown,
): Promise<T> {
  const response = await walletFetch(signer, method, path, payload);
  return (response.status === 204 ? null : await response.json()) as T;
}

/** POST that reports upload progress from 0 to 1, which `fetch` cannot. */
export async function walletUpload<T>(
  signer: WalletSigner,
  path: string,
  payload: unknown,
  onProgress: (fraction: number) => void,
): Promise<T> {
  const body = JSON.stringify(payload);
  const headers = await signedHeaders(signer, body);
  return new Promise<T>((resolve, reject) => {
    const request = new XMLHttpRequest();
    request.open("POST", `${apiClient.getBaseUrl()}${path}`);
    for (const [name, value] of Object.entries(headers))
      request.setRequestHeader(name, value);
    request.timeout = 120_000;
    request.upload.onprogress = (event) => {
      if (event.lengthComputable) onProgress(event.loaded / event.total);
    };
    request.onerror = () =>
      reject(new ApiError("The upload could not reach the server. Try again."));
    request.ontimeout = () =>
      reject(new ApiError("The upload timed out. Refresh to check its status."));
    request.onload = () => {
      let result: unknown = null;
      try {
        result = JSON.parse(request.responseText);
      } catch {
        // Handled below: an unreadable success is still a failure.
      }
      if (request.status >= 200 && request.status < 300 && result !== null)
        resolve(result as T);
      else reject(failure(request.status, result));
    };
    onProgress(0);
    request.send(body);
  });
}
