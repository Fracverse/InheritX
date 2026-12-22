import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const signMessage = vi.fn(async () => "ab".repeat(64));
const push = vi.fn();
vi.mock("@/context/WalletContext", () => ({
  useWallet: () => ({
    address: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    signMessage,
  }),
}));
vi.mock("next/navigation", () => ({
  useParams: () => ({ businessId: "business-1", planId: "plan-1" }),
  useRouter: () => ({ push }),
}));

import BusinessPlanReviewPage from "@/app/asset-owner/business-plans/review/[businessId]/page";
import BusinessSuccessionPlanDetailsPage from "@/app/asset-owner/business-plans/[planId]/page";

const configuration = {
  businessId: "business-1",
  assets: ["asset-1"],
  successors: [{ name: "Sam Owner", email: "sam@example.com", wallet: "", relationship: "Sibling", allocation: 100 }],
  condition: "owner_death",
  guardianCount: 2,
};

describe("business succession review and details", () => {
  beforeEach(() => {
    signMessage.mockClear();
    push.mockClear();
  });

  it("requires explicit owner confirmation before submitting the reviewed configuration", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/api/business-access")) {
        return { ok: true, status: 200, json: async () => ({ businesses: [{ id: "business-1", name: "Acme Ltd" }] }) } as Response;
      }
      if (url.endsWith("/api/businesses/business-1/assets")) {
        return { ok: true, status: 200, json: async () => ({ assets: [{ id: "asset-1", name: "Factory" }] }) } as Response;
      }
      if (init?.method === "POST") {
        return { ok: true, status: 200, json: async () => ({ id: "plan-1" }) } as Response;
      }
      return { ok: true, status: 200, json: async () => configuration } as Response;
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<BusinessPlanReviewPage />);
    await screen.findByText("Acme Ltd");
    const submit = screen.getByRole("button", { name: "Submit reviewed plan" }) as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(screen.getByRole("checkbox"));
    expect(submit.disabled).toBe(false);
    fireEvent.click(submit);

    await waitFor(() => expect(push).toHaveBeenCalledWith("/asset-owner/business-plans/plan-1"));
    const post = fetchMock.mock.calls.find((call) => call[1]?.method === "POST");
    expect(post?.[1]?.body).toBe(JSON.stringify(configuration));
  });

  it("shows authorized plan configuration, status, dates, and transfer distinction", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => ({
      ok: true,
      status: 200,
      json: async () => ({
        id: "plan-1",
        business_id: "business-1",
        configuration,
        status: "submitted",
        created_at: "2026-12-22T00:00:00Z",
        updated_at: "2026-12-22T00:00:00Z",
      }),
    })));
    render(<BusinessSuccessionPlanDetailsPage />);
    expect(await screen.findByText("Sam Owner")).toBeTruthy();
    expect(screen.getByText(/awaiting review/i)).toBeTruthy();
    expect(screen.getByText(/no assets have transferred/i)).toBeTruthy();
    expect(screen.getByText(/Guardian confirmations required: 2/)).toBeTruthy();
  });
});
