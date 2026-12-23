import { describe, expect, it, vi } from "vitest";
import { BusinessAssetsAPI, type AssetSigner } from "@/app/lib/api/businessAssets";

const signer: AssetSigner = {
  address: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  signMessage: vi.fn(async () => "00".repeat(64)),
};

function fixtureClient() {
  return {
    get: vi.fn(async () => ({ data: [{ id: "asset-1", name: "Factory" }] })),
    post: vi.fn(async () => ({ data: { id: "asset-1", name: "Factory" } })),
    put: vi.fn(async () => ({ data: { id: "asset-1", name: "Updated factory" } })),
    delete: vi.fn(async () => ({})),
    getBaseUrl: () => "http://localhost",
  };
}

describe("BusinessAssetsAPI lifecycle", () => {
  it("lists, creates, edits and archives assets through signed requests", async () => {
    const client = fixtureClient();
    const api = new BusinessAssetsAPI(client as never);
    const input = { name: "Factory", category: "company_shares", description: "", declared_legal_owner: null, ownership_share_bps: 5000, quantity: null, identifier: "CERT-1", estimated_value: null, currency: null, ledger_type: "off_chain" as const, network: null, contract_address: null, transfer_restrictions: [] };

    await expect(api.listBusinessAssets("business-1", signer)).resolves.toHaveLength(1);
    await expect(api.createBusinessAsset("business-1", input, signer)).resolves.toMatchObject({ name: "Factory" });
    await expect(api.updateBusinessAsset("asset-1", input, signer)).resolves.toMatchObject({ name: "Updated factory" });
    await expect(api.removeAsset("asset-1", signer)).resolves.toBeUndefined();
    expect(client.get).toHaveBeenCalledWith("/api/businesses/business-1/assets", expect.anything());
    expect(client.post).toHaveBeenCalledWith("/api/businesses/business-1/assets", input, expect.anything());
    expect(client.put).toHaveBeenCalledWith("/api/business-assets/asset-1", input, expect.anything());
    expect(client.delete).toHaveBeenCalledWith("/api/business-assets/asset-1", expect.anything());
  });

  it("validates supporting documents and uploads the signed payload", async () => {
    const client = fixtureClient();
    const api = new BusinessAssetsAPI(client as never);
    const pdf = new File(["%PDF-"], "deed.pdf", { type: "application/pdf" });
    Object.defineProperty(pdf, "arrayBuffer", {
      value: async () => new TextEncoder().encode("%PDF-").buffer,
    });

    await api.uploadDocument("asset-1", pdf, signer);
    expect(client.post).toHaveBeenCalledWith(
      "/api/business-assets/asset-1/documents",
      expect.objectContaining({ filename: "deed.pdf", content_type: "application/pdf" }),
      expect.anything(),
    );

    const unsupported = new File(["text"], "notes.txt", { type: "text/plain" });
    await expect(api.uploadDocument("asset-1", unsupported, signer)).rejects.toThrow(/PDF, JPEG, or PNG/);
  });
});
