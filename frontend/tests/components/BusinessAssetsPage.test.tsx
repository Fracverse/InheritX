import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import type { BusinessAsset } from "@/app/lib/api/businessAssets";
import { server } from "../mocks/server";
import { businessAsset, createTestWallet } from "../mocks/businessWallet";

const wallet = createTestWallet();
vi.mock("@/context/WalletContext", () => ({ useWallet: () => wallet }));
vi.mock("next/navigation", () => ({ useParams: () => ({ businessId: "business-1" }) }));

import BusinessAssetsPage from "@/app/asset-owner/businesses/[businessId]/assets/page";

let assets: BusinessAsset[];
let bodies: Record<string, unknown>[];

/** Accepts a write only if its signature covers the body, as the backend does. */
const signed =
  (respond: (body: Record<string, unknown>) => Response) =>
  async ({ request }: { request: Request }) => {
    if (!(await wallet.isAuthentic(request)))
      return HttpResponse.json({ error: "Invalid signature" }, { status: 401 });
    const text = await request.clone().text();
    const body = text ? JSON.parse(text) : {};
    if (text) bodies.push(body);
    return respond(body);
  };

describe("Business asset registration page", () => {
  beforeEach(() => {
    assets = [];
    bodies = [];
    window.scrollTo = vi.fn();
    server.use(
      http.get("*/api/businesses/business-1/assets", signed(() => HttpResponse.json({ data: assets }))),
    );
  });

  it("validates, registers and lists an asset held by quantity", async () => {
    server.use(
      http.post(
        "*/api/businesses/business-1/assets",
        signed((body) => {
          assets = [businessAsset({ ...body, quantity: "250.5000000" })];
          return HttpResponse.json({ data: assets[0] }, { status: 201 });
        }),
      ),
    );
    const user = userEvent.setup();
    render(<BusinessAssetsPage />);
    expect(await screen.findByText("No assets registered yet.")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Register asset" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Identification details is required.");
    expect(bodies).toHaveLength(0);

    await user.type(screen.getByLabelText(/^Asset name/), "Spare parts");
    await user.selectOptions(screen.getByLabelText(/^Category/), "Equipment");
    await user.type(screen.getByLabelText(/^Identification details/), "SN-42");
    await user.selectOptions(screen.getByLabelText(/^Held as/), "Quantity");
    await user.type(screen.getByLabelText(/^Units held/), "250.5");
    await user.type(screen.getByLabelText(/^Estimated value/), "10.999");
    await user.click(screen.getByRole("button", { name: "Register asset" }));
    expect(bodies).toHaveLength(0);
    await user.clear(screen.getByLabelText(/^Estimated value/));
    await user.type(screen.getByLabelText(/^Estimated value/), "10.99");
    await user.click(screen.getByRole("button", { name: "Register asset" }));

    expect(await screen.findByText("Equipment · 250.5 units · 10.99 USD")).toBeInTheDocument();
    expect(screen.getByText("Reference: SN-42")).toBeInTheDocument();
    expect(screen.getByLabelText(/^Asset name/)).toHaveValue("");
    expect(bodies[0]).toMatchObject({
      name: "Spare parts",
      category: "equipment",
      identifier: "SN-42",
      quantity: "250.5",
      ownership_share_bps: null,
      estimated_value: "10.99",
      currency: "USD",
      ledger_type: "off_chain",
    });
  });

  it("keeps on-chain details and transfer restrictions when editing", async () => {
    assets = [
      businessAsset({
        ledger_type: "on_chain",
        network: "Stellar",
        contract_address: "CCONTRACT",
        transfer_restrictions: ["Board approval"],
      }),
    ];
    server.use(
      http.put("*/api/business-assets/asset-1", signed((body) => HttpResponse.json({ data: { ...assets[0], ...body } }))),
    );
    const user = userEvent.setup();
    render(<BusinessAssetsPage />);
    await user.click(await screen.findByRole("button", { name: "Edit" }));
    expect(screen.getByLabelText(/^Percentage owned/)).toHaveValue("50.5");
    await user.type(screen.getByLabelText(/^Asset name/), " II");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByText("Founder shares II updated.")).toBeInTheDocument();
    expect(bodies[0]).toMatchObject({
      name: "Founder shares II",
      ownership_share_bps: 5050,
      ledger_type: "on_chain",
      network: "Stellar",
      contract_address: "CCONTRACT",
      transfer_restrictions: ["Board approval"],
    });
  });

  it("does not offer to edit or archive an asset in an unfinished plan", async () => {
    assets = [
      businessAsset({
        can_remove: false,
        plans: [
          { id: "plan-1", kind: "business_succession", token_address: null, status: "submitted", assigned_at: "", blocks_removal: true },
        ],
      }),
    ];
    render(<BusinessAssetsPage />);
    expect(await screen.findByRole("button", { name: "Archive" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Edit" })).toBeDisabled();
    expect(screen.getByText(/Assigned to a plan that is still in progress/)).toBeInTheDocument();
  });

  it("archives an asset and shows a refusal from the backend", async () => {
    assets = [businessAsset()];
    let refused = true;
    server.use(
      http.delete(
        "*/api/business-assets/asset-1",
        signed(() => {
          if (refused) return HttpResponse.json({ error: "Assigned to a plan" }, { status: 409 });
          assets = [];
          return HttpResponse.json({ status: "ok" });
        }),
      ),
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    const user = userEvent.setup();
    render(<BusinessAssetsPage />);
    await user.click(await screen.findByRole("button", { name: "Archive" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Assigned to a plan");
    refused = false;
    await user.click(screen.getByRole("button", { name: "Archive" }));
    expect(await screen.findByText("No assets registered yet.")).toBeInTheDocument();
  });

  it("uploads evidence with progress, and reports files it cannot accept", async () => {
    assets = [businessAsset()];
    server.use(
      http.post(
        "*/api/business-assets/asset-1/documents",
        signed((body) => {
          const document = {
            id: "doc-1",
            document_type: "supporting_evidence",
            filename: String(body.filename),
            content_type: "application/pdf",
            size_bytes: 2048,
            uploaded_at: "2026-12-01T00:00:00Z",
          };
          assets = [businessAsset({ documents: [document] })];
          return HttpResponse.json({ data: document }, { status: 201 });
        }),
      ),
    );
    render(<BusinessAssetsPage />);
    const input = await screen.findByLabelText("Upload evidence for Founder shares");
    fireEvent.change(input, { target: { files: [new File(["x"], "notes.txt", { type: "text/plain" })] } });
    expect(await screen.findByText(/notes.txt was not uploaded. Upload a PDF, JPEG, or PNG/)).toBeInTheDocument();

    const pdf = new File(["%PDF-"], "deed.pdf", { type: "application/pdf" });
    Object.defineProperty(pdf, "arrayBuffer", { value: async () => new TextEncoder().encode("%PDF-").buffer });
    fireEvent.change(input, { target: { files: [pdf] } });
    expect(screen.getByText("Uploading deed.pdf…")).toBeInTheDocument();
    expect(await screen.findByText("deed.pdf uploaded.")).toBeInTheDocument();
    expect(await screen.findByText("deed.pdf (2 KB)")).toBeInTheDocument();
    expect(bodies[0]).toMatchObject({ content_type: "application/pdf", content_base64: "JVBERi0=" });
  });
});
