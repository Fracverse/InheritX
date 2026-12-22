import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { generateKeyPairSync, sign, verify } from "node:crypto";
import { StrKey } from "@stellar/stellar-sdk";
import { server } from "../mocks/server";

// Node's crypto rather than stellar-sdk's Keypair, which rejects jsdom's Uint8Array.
function createKeypair() {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  return { publicKey, privateKey, hex: raw.toString("hex"), address: StrKey.encodeEd25519PublicKey(raw) };
}
const keypair = createKeypair();
const wallet = {
  address: keypair.address as string | null,
  signMessage: vi.fn(async (message: string) =>
    sign(null, Buffer.from(message), keypair.privateKey).toString("base64"),
  ),
  openModal: vi.fn(),
};
const push = vi.fn();

vi.mock("@/context/WalletContext", () => ({ useWallet: () => wallet }));
vi.mock("next/navigation", () => ({
  useParams: () => ({ assetId: "asset-1" }),
  useRouter: () => ({ push, back: vi.fn() }),
}));

import BusinessAssetPage from "@/app/asset-owner/assets/[assetId]/page";

const URL_PATTERN = "*/api/business-assets/asset-1";
const asset = {
  id: "asset-1",
  business_id: "business-1",
  business_name: "Harbour Group",
  registered_by: keypair.address,
  name: "Harbour Warehouse",
  category: "Real estate",
  description: "Two-storey warehouse",
  declared_legal_owner: "Harbour Holdings Ltd",
  ownership_share_bps: 7550,
  estimated_value: "90071992547409931.25",
  currency: "USD",
  valued_at: null,
  ledger_type: "off_chain",
  network: null,
  contract_address: null,
  verification_status: "pending",
  verified_at: null,
  transfer_restrictions: ["Board approval required"],
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
  documents: [
    { id: "doc-1", document_type: "deed", filename: "deed.pdf", content_type: "application/pdf", size_bytes: 2048, uploaded_at: "2026-01-01T00:00:00Z" },
  ],
  plans: [
    { id: "plan-1", token_address: "USDC", status: "ACTIVE", assigned_at: "2026-01-02T00:00:00Z", blocks_removal: true },
  ],
  can_remove: false,
};

const serve = (overrides = {}) =>
  server.use(http.get(URL_PATTERN, () => HttpResponse.json({ status: "ok", data: { ...asset, ...overrides } })));

async function openAsset() {
  const user = userEvent.setup();
  render(<BusinessAssetPage />);
  await user.click(screen.getByRole("button", { name: "Sign to view asset" }));
  return user;
}

describe("Business asset details page", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    wallet.address = keypair.address;
  });

  it("asks for a wallet and requests nothing when disconnected", async () => {
    wallet.address = null;
    render(<BusinessAssetPage />);
    await userEvent.click(screen.getByRole("button", { name: "Connect wallet" }));
    expect(wallet.openModal).toHaveBeenCalled();
    expect(wallet.signMessage).not.toHaveBeenCalled();
  });

  it("signs the request with the wallet and shows every section", async () => {
    let headers = new Headers();
    server.use(
      http.get(URL_PATTERN, ({ request }) => {
        headers = request.headers;
        return HttpResponse.json({ status: "ok", data: asset });
      }),
    );
    await openAsset();

    expect(await screen.findByRole("heading", { name: "Harbour Warehouse" })).toBeInTheDocument();
    expect(headers.get("x-public-key")).toBe(keypair.hex);
    expect(
      verify(
        null,
        Buffer.from(`${headers.get("x-timestamp")}.`),
        keypair.publicKey,
        Buffer.from(headers.get("x-signature")!, "hex"),
      ),
    ).toBe(true);

    for (const text of [
      "Real estate", "Two-storey warehouse", "Harbour Group", "Harbour Holdings Ltd", "75.5%",
      "90,071,992,547,409,931.25 USD", "Verification pending", "Board approval required", "deed.pdf",
    ]) {
      expect(screen.getByText(text)).toBeInTheDocument();
    }
    expect(screen.getByRole("link", { name: /USDC Plan/ })).toHaveAttribute("href", "/asset-owner/plans/plan-1");
    expect(screen.getByText(/does not establish, transfer or prove legal ownership/)).toBeInTheDocument();
  });

  it("distinguishes off-chain from on-chain assets", async () => {
    serve();
    await openAsset();
    expect(await screen.findByText("Off-chain asset")).toBeInTheDocument();
    expect(screen.queryByText("Contract address")).not.toBeInTheDocument();
  });

  it("shows the chain reference of an on-chain asset", async () => {
    serve({ ledger_type: "on_chain", network: "Stellar Testnet", contract_address: "CCONTRACT" });
    await openAsset();
    expect(await screen.findByText("On-chain asset")).toBeInTheDocument();
    expect(screen.getByText("CCONTRACT")).toBeInTheDocument();
    expect(screen.queryByText("Off-chain asset")).not.toBeInTheDocument();
  });

  it("shows no asset data to an unauthorized user", async () => {
    server.use(http.get(URL_PATTERN, () => HttpResponse.json({ error: "no" }, { status: 403 })));
    await openAsset();
    expect(await screen.findByRole("alert")).toHaveTextContent("not authorized");
    expect(screen.queryByText("Harbour Warehouse")).not.toBeInTheDocument();
  });

  it("discards loaded details when the wallet changes", async () => {
    serve();
    const user = userEvent.setup();
    const { rerender } = render(<BusinessAssetPage />);
    await user.click(screen.getByRole("button", { name: "Sign to view asset" }));
    await screen.findByRole("heading", { name: "Harbour Warehouse" });
    wallet.address = createKeypair().address;
    rerender(<BusinessAssetPage />);
    expect(screen.queryByText("Harbour Warehouse")).not.toBeInTheDocument();
  });

  it("disables removal while a plan is in progress", async () => {
    serve();
    await openAsset();
    expect(await screen.findByRole("button", { name: "Remove asset" })).toBeDisabled();
  });

  it("removes after confirmation, and reports a conflict from the backend", async () => {
    serve({ plans: [], can_remove: true });
    let attempts = 0;
    server.use(
      http.delete(URL_PATTERN, () =>
        ++attempts === 1
          ? HttpResponse.json({ error: "Assigned to a plan in progress" }, { status: 409 })
          : HttpResponse.json({ status: "ok" }),
      ),
    );
    const user = await openAsset();
    await user.click(await screen.findByRole("button", { name: "Remove asset" }));
    expect(attempts).toBe(0);
    await user.click(screen.getByRole("button", { name: "Confirm removal" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Assigned to a plan in progress");
    expect(push).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Remove asset" }));
    await user.click(screen.getByRole("button", { name: "Confirm removal" }));
    await waitFor(() => expect(push).toHaveBeenCalledWith("/asset-owner"));
  });

  it("downloads a document with its own signature", async () => {
    serve();
    let signed: string | null = null;
    server.use(
      http.get(`${URL_PATTERN}/documents/doc-1/download`, ({ request }) => {
        signed = request.headers.get("x-signature");
        return new HttpResponse("deed bytes");
      }),
    );
    URL.createObjectURL = vi.fn(() => "blob:deed");
    URL.revokeObjectURL = vi.fn();
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    const user = await openAsset();
    await user.click(await screen.findByRole("button", { name: "Download deed.pdf" }));
    await waitFor(() => expect(URL.createObjectURL).toHaveBeenCalled());
    expect(signed).toMatch(/^[0-9a-f]{128}$/);
  });

  it("explains when the caller's role does not allow removal", async () => {
    serve({ plans: [], can_remove: false });
    await openAsset();
    expect(await screen.findByRole("button", { name: "Remove asset" })).toBeDisabled();
    expect(screen.getByText(/Your role in this business/)).toBeInTheDocument();
  });
});
