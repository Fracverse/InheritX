/** Wallet-signed requests for the Business Succession endpoints. */
import { StrKey } from "@stellar/stellar-sdk";
import { ApiError, apiClient } from "./client";

export interface WalletSigner {
  address: string;
  signMessage: (message: string) => Promise<string>;
}

const toHex = (bytes: Uint8Array) =>
  Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

/** Wallets return base64; the backend expects hex. */
function signatureToHex(signature: string): string {
  if (/^[0-9a-f]{128}$/i.test(signature)) return signature;
  return toHex(Uint8Array.from(atob(signature), (character) => character.charCodeAt(0)));
}

let lastTimestamp = 0;

/**
 * Ed25519 signatures are deterministic and the backend accepts each one once,
 * so two body-less requests in the same second would be rejected as a replay.
 */
function nextTimestamp(): number {
  lastTimestamp = Math.max(Math.floor(Date.now() / 1000), lastTimestamp + 1);
  return lastTimestamp;
}

/** Headers proving control of the wallet. `body` must be the exact text sent. */
export async function walletHeaders(
  signer: WalletSigner,
  body = "",
): Promise<Record<string, string>> {
  if (!StrKey.isValidEd25519PublicKey(signer.address)) {
    throw new Error("The connected wallet address is not a valid Stellar account.");
  }
  const timestamp = nextTimestamp();
  // Matches the backend's canonical "{timestamp}.{body}" payload.
  const signature = await signer.signMessage(`${timestamp}.${body}`);
  return {
    "X-Public-Key": toHex(StrKey.decodeEd25519PublicKey(signer.address)),
    "X-Timestamp": String(timestamp),
    "X-Signature": signatureToHex(signature),
  };
}

/** Sends one signed JSON request. Never retried: a signature works only once. */
export async function sendSigned(
  signer: WalletSigner,
  path: string,
  method: string,
  value?: unknown,
) {
  const body = value === undefined ? "" : JSON.stringify(value);
  const headers = await walletHeaders(signer, body);
  let response: Response;
  try {
    response = await fetch(`${apiClient.getBaseUrl()}${path}`, {
      method,
      headers: { "Content-Type": "application/json", ...headers },
      ...(value === undefined ? {} : { body }),
    });
  } catch (cause) {
    throw new ApiError("Could not reach the server.", undefined, undefined, { cause });
  }
  if (response.status === 204) return null;
  if (!response.ok) {
    const details = await response.json().catch(() => null);
    throw new ApiError(
      details?.error || `Request failed (${response.status})`,
      response.status,
      details,
    );
  }
  return response.json();
}
