import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import BusinessVerificationQueuePage from "@/app/admin/business-verifications/page";

const view = {
  business_id: "business-1",
  business_name: "Acme Ltd",
  registration_number: "A-1",
  country: "Nigeria",
  status: "submitted",
  submitted_at: "2026-01-01T00:00:00Z",
  reviewed_at: null,
  feedback: null as string | null,
  requested_documents: [] as string[],
  requirements: [
    {
      document_type: "ownership_evidence",
      label: "Ownership evidence",
      description: "…",
      required: true,
    },
  ],
  missing_documents: [],
  documents: [],
  history: [],
  can_submit_evidence: false,
};

let reviews: any[];
let reviewResponse: { status: number; body: unknown };

beforeEach(() => {
  localStorage.setItem("auth_token", "admin-token");
  reviews = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: string, init: RequestInit) => {
      const json = (body: unknown, status = 200) =>
        new Response(JSON.stringify(body), {
          status,
          headers: { "Content-Type": "application/json" },
        });
      if ((init.headers as any).Authorization !== "Bearer admin-token")
        return json({ error: "Unauthorized" }, 401);
      if (input.endsWith("/review")) {
        reviews.push(JSON.parse(String(init.body)));
        return json(reviewResponse.body, reviewResponse.status);
      }
      if (input.endsWith("/business-1")) return json({ data: view });
      return json({ data: [view] });
    }),
  );
});
afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
});

const button = (name: string) =>
  screen.getByRole("button", { name }) as HTMLButtonElement;

async function openReview() {
  render(<BusinessVerificationQueuePage />);
  fireEvent.click(await screen.findByRole("button", { name: /Acme Ltd/ }));
  await screen.findByRole("region", { name: "Review Acme Ltd" });
}

describe("BusinessVerificationQueuePage", () => {
  it("requires feedback to request documents and sends the selection", async () => {
    reviewResponse = {
      status: 200,
      body: {
        data: {
          ...view,
          status: "more_information_required",
          feedback: "Out of date",
        },
      },
    };
    await openReview();
    expect(button("Request more information").disabled).toBe(true);
    expect(button("Reject").disabled).toBe(true);
    expect(button("Approve").disabled).toBe(false);
    fireEvent.click(screen.getByLabelText("Ownership evidence"));
    fireEvent.change(screen.getByLabelText(/Feedback for the owner/), {
      target: { value: "Out of date" },
    });
    expect(button("Approve").disabled).toBe(true);
    fireEvent.click(button("Request more information"));
    expect(
      await screen.findByText("Status: More information required"),
    ).toBeTruthy();
    expect(reviews).toEqual([
      {
        decision: "request_documents",
        feedback: "Out of date",
        requested_documents: ["ownership_evidence"],
      },
    ]);
    // Decided, so no second decision is offered.
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
  });

  it("keeps the review open when the backend refuses the decision", async () => {
    reviewResponse = { status: 409, body: { error: "The business details changed" } };
    await openReview();
    fireEvent.click(button("Approve"));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "The business details changed",
    );
    expect(button("Approve").disabled).toBe(false);
  });
});
