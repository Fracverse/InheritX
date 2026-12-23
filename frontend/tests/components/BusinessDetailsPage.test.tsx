import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { server } from "../mocks/server";
import { business, createTestWallet, plan } from "../mocks/businesses";

const owner = createTestWallet();
const wallet = {
  address: owner.address as string | null,
  kit: {},
  signMessage: owner.signMessage,
  openModal: vi.fn(),
};
vi.mock("@/context/WalletContext", () => ({ useWallet: () => wallet }));
vi.mock("next/navigation", () => ({
  useParams: () => ({ businessId: "business-1", planId: "plan-1" }),
}));

import BusinessDetailsPage from "@/app/asset-owner/businesses/[businessId]/page";
import BusinessPlanPage from "@/app/asset-owner/businesses/[businessId]/plans/[planId]/page";
import { formatDate } from "@/util/date";

const URL_PATTERN = "*/api/businesses/business-1";
const serve = (overrides = {}) =>
  server.use(http.get(URL_PATTERN, () => HttpResponse.json(business(overrides))));

describe("Business details page", () => {
  beforeEach(() => {
    wallet.address = owner.address;
  });

  it("shows the profile from the backend", async () => {
    let headers = new Headers();
    server.use(
      http.get(URL_PATTERN, ({ request }) => {
        headers = request.headers;
        return HttpResponse.json(business());
      }),
    );
    render(<BusinessDetailsPage />);
    expect(await screen.findByRole("heading", { name: "Northwind Foods" })).toBeInTheDocument();
    expect(owner.signed(headers)).toBe(true);

    for (const text of [
      "Family food business",
      "Food production",
      "NF-100",
      "Nigeria",
      "1 Marina Road, Lagos",
      "Olive Obi",
      "certificate.pdf",
      `Created ${formatDate("2026-01-05T12:00:00Z")} · Updated ${formatDate("2026-02-10T12:00:00Z")}`,
    ]) {
      expect(screen.getByText(text)).toBeInTheDocument();
    }
    expect(screen.getByRole("link", { name: "https://northwind.example" })).toHaveAttribute(
      "href",
      "https://northwind.example",
    );
  });

  it.each([
    ["draft", "Draft"],
    ["pending", "Pending verification"],
    ["verified", "Verified"],
    ["rejected", "Verification rejected"],
  ])("states the %s verification status", async (status, label) => {
    serve({ status });
    render(<BusinessDetailsPage />);
    const section = await screen.findByRole("region", { name: "Verification status" });
    expect(within(section).getByText(label)).toBeInTheDocument();
  });

  it("offers editing, plan creation and each associated plan to the owner", async () => {
    serve({ plans: [plan(), plan({ id: "plan-2", kind: "inheritance", stage: "active" })] });
    render(<BusinessDetailsPage />);
    expect(await screen.findByRole("link", { name: "Edit profile" })).toHaveAttribute(
      "href",
      "/asset-owner/businesses/new?id=business-1",
    );
    expect(screen.getByRole("link", { name: "Create plan" })).toHaveAttribute(
      "href",
      "/asset-owner/business-plans/new",
    );
    const plans = screen.getByRole("region", { name: "Linked succession plans" });
    expect(within(plans).getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual([
      "/asset-owner/businesses/business-1/plans/plan-1",
      "/asset-owner/plans/plan-2",
    ]);
  });

  it("does not offer a viewer actions the backend would refuse", async () => {
    serve({ your_role: "viewer", can_edit: false });
    render(<BusinessDetailsPage />);
    await screen.findByRole("heading", { name: "Northwind Foods" });
    expect(screen.queryByRole("link", { name: "Edit profile" })).not.toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Create plan" })).not.toBeInTheDocument();
  });

  it("handles missing information", async () => {
    serve({
      description: "",
      industry: "",
      registration_number: "",
      country: "",
      address: "",
      website: "javascript:alert(1)",
      owner_name: "",
      documents: [],
      plans: [],
    });
    render(<BusinessDetailsPage />);
    expect(await screen.findAllByText("Not provided")).toHaveLength(6);
    expect(screen.getByText("No business description provided.")).toBeInTheDocument();
    expect(screen.getByText("No documents have been added.")).toBeInTheDocument();
    expect(screen.getByText("No succession plans yet")).toBeInTheDocument();
  });

  it("shows nothing of a business the wallet has no access to", async () => {
    server.use(
      http.get(URL_PATTERN, () => HttpResponse.json({ error: "Business not found" }, { status: 404 })),
    );
    render(<BusinessDetailsPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Business not found");
    expect(screen.queryByText("Registration details")).not.toBeInTheDocument();
  });

  it("opens documents with a signed request and reports failures", async () => {
    const tab = { location: { href: "" }, close: vi.fn() };
    vi.stubGlobal("open", vi.fn(() => tab));
    URL.createObjectURL = vi.fn(() => "blob:document");
    serve();
    let signed = false;
    server.use(
      http.get("*/api/kyc/documents/document-1", ({ request }) => {
        signed = owner.signed(request.headers);
        return new HttpResponse("%PDF-");
      }),
    );
    render(<BusinessDetailsPage />);
    await userEvent.click(await screen.findByRole("button", { name: "Open certificate.pdf" }));
    await vi.waitFor(() => expect(tab.location.href).toBe("blob:document"));
    expect(signed).toBe(true);

    server.use(
      http.get("*/api/kyc/documents/document-1", () =>
        HttpResponse.json({ error: "Document content is not available" }, { status: 404 }),
      ),
    );
    await userEvent.click(await screen.findByRole("button", { name: "Open certificate.pdf" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Document content is not available");
    expect(tab.close).toHaveBeenCalled();
    vi.unstubAllGlobals();
  });

  it("asks for a wallet when disconnected", () => {
    wallet.address = null;
    render(<BusinessDetailsPage />);
    expect(screen.getByRole("button", { name: "Connect wallet" })).toBeInTheDocument();
  });
});

describe("Business plan page", () => {
  beforeEach(() => {
    wallet.address = owner.address;
  });

  it("shows an associated plan", async () => {
    serve();
    render(<BusinessPlanPage />);
    expect(await screen.findByRole("heading", { name: "Succession plan" })).toBeInTheDocument();
    for (const text of ["Pending", "Owner death", "Ada Obi", "100%"]) {
      expect(screen.getByText(text)).toBeInTheDocument();
    }
  });

  it("reports a plan that is not part of the business", async () => {
    serve({ plans: [] });
    render(<BusinessPlanPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("not part of the business");
  });
});
