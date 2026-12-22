import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { SubmittedPlan } from "@/components/business-succession/SubmittedPlan";
import { server } from "../mocks/server";
import { createTestWallet } from "../mocks/businessWallet";

const signer = createTestWallet();
const URL_PATTERN = "*/api/businesses/business-1/succession-plans/plan-1/successors";
const successors = [{ name: "Ada", email: "Ada@example.com", wallet: "", relationship: "Partner" }];
const show = () =>
  render(<SubmittedPlan businessId="business-1" planId="plan-1" successors={successors} signer={signer} />);

describe("SubmittedPlan", () => {
  it("reports 'not invited' when the backend has no invitation records", async () => {
    server.use(http.get(URL_PATTERN, () => new HttpResponse(null, { status: 404 })));
    show();
    expect(await screen.findByText("Not invited")).toBeInTheDocument();
  });

  it("does not guess a status on failure, and updates it on refresh", async () => {
    server.use(http.get(URL_PATTERN, () => new HttpResponse(null, { status: 500 })));
    show();
    expect(await screen.findByText("Status unavailable")).toBeInTheDocument();
    expect(screen.queryByText("Not invited")).not.toBeInTheDocument();

    server.use(
      http.get(URL_PATTERN, () => HttpResponse.json([{ email: "ada@example.com", status: "accepted" }])),
    );
    await userEvent.click(screen.getByRole("button", { name: "Refresh status" }));
    expect(await screen.findByText("Accepted")).toBeInTheDocument();
  });
});
