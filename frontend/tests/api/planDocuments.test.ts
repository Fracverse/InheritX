import { generateKeyPairSync, sign, verify } from "node:crypto";
import { StrKey } from "@stellar/stellar-sdk";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  MAX_DOCUMENT_BYTES,
  PlanDocumentsAPI,
  validateDocumentFile,
} from "@/app/lib/api/planDocuments";

const { publicKey, privateKey } = generateKeyPairSync("ed25519");
// The raw key is the last 32 bytes of its DER encoding.
const rawPublicKey = publicKey
  .export({ type: "spki", format: "der" })
  .subarray(-32);
const signMessage = vi.fn(async (message: string) =>
  sign(null, Buffer.from(message), privateKey).toString("base64"),
);
const walletApi = () =>
  new PlanDocumentsAPI(
    { type: "wallet", address: StrKey.encodeEd25519PublicKey(rawPublicKey), signMessage },
    "https://api.test",
  );
const pdf = () => new File(["%PDF-1.7"], "deed.pdf");

function stubFetch(respond: () => Response) {
  const fetch = vi.fn(async (_url: string, _init: RequestInit) => respond());
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

afterEach(() => {
  vi.unstubAllGlobals();
  signMessage.mockClear();
});

describe("PlanDocumentsAPI", () => {
  it("signs exactly the body it sends", async () => {
    const fetch = stubFetch(() => Response.json({ data: { id: "d1" } }));
    const stages: string[] = [];
    await walletApi().create(
      "plan/1",
      pdf(),
      { category: "registration", title: "Deed", shared_with: [] },
      (stage) => stages.push(stage),
    );

    const [url, init] = fetch.mock.calls[0];
    const headers = init.headers as Record<string, string>;
    expect(url).toBe("https://api.test/api/plans/plan%2F1/documents");
    expect(headers["X-Public-Key"]).toBe(
      rawPublicKey.toString("hex"),
    );
    expect(
      verify(
        null,
        Buffer.from(`${headers["X-Timestamp"]}.${init.body}`),
        publicKey,
        Buffer.from(headers["X-Signature"], "hex"),
      ),
    ).toBe(true);
    const body = JSON.parse(init.body as string);
    expect(atob(body.content_base64)).toBe("%PDF-1.7");
    expect(body.filename).toBe("deed.pdf");
    expect(stages).toEqual(["reading", "authorizing", "processing"]);
  });

  it("never reuses a signature for requests made in the same second", async () => {
    const fetch = stubFetch(() =>
      Response.json({ data: { can_manage: true, documents: [] } }),
    );
    const api = walletApi();
    await api.list("p");
    await api.list("p");
    const signatures = fetch.mock.calls.map(
      ([, init]) => (init.headers as Record<string, string>)["X-Signature"],
    );
    expect(new Set(signatures).size).toBe(2);
  });

  it("surfaces a rejected download, without retrying or saving a file", async () => {
    const fetch = stubFetch(() =>
      Response.json(
        { error: "You do not have access to this document" },
        { status: 403 },
      ),
    );
    const createObjectURL = vi.fn();
    vi.stubGlobal("URL", Object.assign(URL, { createObjectURL }));
    await expect(
      walletApi().download("p", "d", {
        version: 1,
        filename: "deed.pdf",
        content_type: "application/pdf",
        size_bytes: 8,
        sha256: "00".repeat(32),
        status: "available",
        failure_reason: null,
        uploaded_by: "",
        created_at: "",
      }),
    ).rejects.toMatchObject({
      message: "You do not have access to this document",
      statusCode: 403,
    });
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(createObjectURL).not.toHaveBeenCalled();
  });

  it("validates files before upload", () => {
    expect(validateDocumentFile(pdf())).toBeNull();
    expect(validateDocumentFile(new File(["x"], "a.exe"))).toMatch(/PDF/);
    expect(validateDocumentFile(new File([], "a.pdf"))).toMatch(/empty/);
    const big = pdf();
    Object.defineProperty(big, "size", { value: MAX_DOCUMENT_BYTES + 1 });
    expect(validateDocumentFile(big)).toMatch(/10 MB/);
  });
});
