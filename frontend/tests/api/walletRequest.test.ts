import { generateKeyPairSync, sign, verify } from "node:crypto";
import { StrKey } from "@stellar/stellar-sdk";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/app/lib/api/client";
import { walletRequest } from "@/app/lib/api/walletRequest";

// Node's ed25519: the SDK's Keypair rejects jsdom's Uint8Array.
const { privateKey, publicKey } = generateKeyPairSync("ed25519");
const rawPublicKey = Buffer.from(
  publicKey.export({ format: "jwk" }).x!,
  "base64url",
);
const respond = (status: number, body?: unknown) => ({
  ok: status < 400,
  status,
  json: async () => {
    if (body === undefined) throw new SyntaxError("no body");
    return body;
  },
});

/** Signs like Freighter: raw ed25519 bytes returned as base64. */
const signer = {
  address: StrKey.encodeEd25519PublicKey(rawPublicKey),
  signMessage: async (message: string) =>
    sign(null, Buffer.from(message), privateKey).toString("base64"),
};

afterEach(() => vi.unstubAllGlobals());

describe("walletRequest", () => {
  it("sends a base64 wallet signature as the hex the backend verifies", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) => respond(200, { ok: true }));
    vi.stubGlobal("fetch", fetchMock);
    await walletRequest(signer, "POST", "/api/x", { a: 1 });

    const init = fetchMock.mock.calls[0][1] as {
      headers: Record<string, string>;
      body: string;
    };
    expect(init.headers["X-Signature"]).toMatch(/^[0-9a-f]{128}$/);
    expect(init.headers["X-Public-Key"]).toBe(
      rawPublicKey.toString("hex"),
    );
    expect(
      verify(
        null,
        Buffer.from(`${init.headers["X-Timestamp"]}.${init.body}`),
        publicKey,
        Buffer.from(init.headers["X-Signature"], "hex"),
      ),
    ).toBe(true);
  });

  it("never repeats a signature, even for identical simultaneous requests", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) => respond(200, {}));
    vi.stubGlobal("fetch", fetchMock);
    await Promise.all(
      Array.from({ length: 4 }, () => walletRequest(signer, "GET", "/api/x")),
    );
    const signatures = fetchMock.mock.calls.map(
      ([, init]) => (init as { headers: Record<string, string> }).headers["X-Signature"],
    );
    expect(new Set(signatures).size).toBe(4);
  });

  it("keeps working after a rejected signature prompt", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => respond(200, { ok: true })));
    const declined = {
      ...signer,
      signMessage: () => Promise.reject(new Error("User declined")),
    };
    await expect(walletRequest(declined, "GET", "/api/x")).rejects.toThrow(
      "User declined",
    );
    await expect(walletRequest(signer, "GET", "/api/x")).resolves.toEqual({
      ok: true,
    });
  });

  it("reports the backend's message, or the status when there is none", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => respond(422, { error: "Too much" })));
    await expect(walletRequest(signer, "GET", "/api/x")).rejects.toThrow("Too much");
    vi.stubGlobal("fetch", vi.fn(async () => respond(410)));
    const error = await walletRequest(signer, "GET", "/api/x").catch((e) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect(error.statusCode).toBe(410);
  });
});
