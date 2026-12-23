import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { server } from "../mocks/server";
import { businessAsset, createTestWallet } from "../mocks/businessWallet";

const wallet = createTestWallet();
const successorWallet = createTestWallet().address;
vi.mock("@/context/WalletContext", () => ({ useWallet: () => wallet }));

import BusinessPlanWizardPage from "@/app/asset-owner/business-plans/new/page";

const BASE = "*/api/businesses/business-1";
const shares = businessAsset();
const van = businessAsset({
  id: "asset-2",
  name: "Delivery van",
  category: "equipment",
  description: "Refrigerated",
  ownership_share_bps: null,
  quantity: "3.0000000",
});
const pledged = businessAsset({
  id: "asset-3",
  name: "Warehouse",
  category: "property",
  eligible_for_plan: false,
  can_remove: false,
  ineligibility_reason: "Already assigned to another plan that is still in progress",
  plans: [
    {
      id: "12345678-aaaa",
      kind: "business_succession",
      token_address: null,
      status: "submitted",
      assigned_at: "2026-12-01T00:00:00Z",
      blocks_removal: true,
    },
  ],
});

interface Recorded {
  method: string;
  path: string;
  body: Record<string, unknown> | null;
}
let requests: Recorded[];
let draft: Record<string, unknown> | null;

/** Rejects any request a real backend would reject for its signature. */
function signed(respond: (body: Record<string, unknown> | null) => Response) {
  return async ({ request }: { request: Request }) => {
    if (!(await wallet.isAuthentic(request)))
      return HttpResponse.json({ error: "Invalid signature" }, { status: 401 });
    const text = await request.clone().text();
    const body = text ? JSON.parse(text) : null;
    requests.push({ method: request.method, path: new URL(request.url).pathname, body });
    return respond(body);
  };
}
const sent = (method: string, suffix: string) =>
  requests.filter((r) => r.method === method && r.path.endsWith(suffix));

async function start(user: UserEvent) {
  render(<BusinessPlanWizardPage />);
  await screen.findByRole("option", { name: "Acme Ltd" });
  await user.selectOptions(screen.getByLabelText("Registered business"), "business-1");
  await user.click(screen.getByRole("button", { name: "Continue" }));
}
const next = (user: UserEvent) => user.click(screen.getByRole("button", { name: "Continue" }));

async function fillSuccessor(user: UserEvent, row: number, name: string, email: string) {
  await user.type(screen.getByLabelText(`Successor ${row} name`), name);
  await user.type(screen.getByLabelText(`Successor ${row} email`), email);
  await user.type(screen.getByLabelText(`Successor ${row} relationship`), "Partner");
}

describe("Business succession wizard", () => {
  beforeEach(() => {
    requests = [];
    draft = null;
    server.use(
      http.get(
        "*/api/business-access",
        signed(() =>
          HttpResponse.json({
            businesses: [
              { id: "business-1", name: "Acme Ltd", your_role: "owner" },
              { id: "business-2", name: "Not mine", your_role: "viewer" },
            ],
          }),
        ),
      ),
      http.get(`${BASE}/assets`, signed(() => HttpResponse.json({ status: "ok", data: [shares, van, pledged] }))),
      http.get(
        `${BASE}/succession-draft`,
        signed(() => (draft ? HttpResponse.json(draft) : new HttpResponse(null, { status: 404 }))),
      ),
      http.put(
        `${BASE}/succession-draft`,
        signed((body) => {
          draft = body;
          return HttpResponse.json(body);
        }),
      ),
      http.delete(`${BASE}/succession-draft`, signed(() => new HttpResponse(null, { status: 204 }))),
      http.post(
        `${BASE}/succession-plans`,
        signed(() => HttpResponse.json({ id: "plan-1", status: "submitted" })),
      ),
      http.get(
        `${BASE}/succession-plans/plan-1/successors`,
        signed(() => HttpResponse.json([{ email: "ada@example.com", status: "invited" }])),
      ),
    );
  });

  it("creates a plan from start to finish and shows invitation statuses", async () => {
    const user = userEvent.setup();
    await start(user);
    expect(screen.queryByRole("option", { name: "Not mine" })).not.toBeInTheDocument();

    // Assets
    await user.click(await screen.findByLabelText("Founder shares"));
    await user.click(screen.getByLabelText("Delivery van"));
    await next(user);

    // Successors: nothing can proceed until every row is complete.
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await fillSuccessor(user, 1, "Ada", "Ada@example.com");
    await user.type(screen.getByLabelText("Successor 1 wallet"), successorWallet);
    await user.click(screen.getByRole("button", { name: "Add successor" }));
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await fillSuccessor(user, 2, "Grace", "grace@example.com");
    await next(user);

    // Allocations
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await user.clear(screen.getByLabelText("Default share for Ada"));
    await user.type(screen.getByLabelText("Default share for Ada"), "60");
    await user.clear(screen.getByLabelText("Default share for Grace"));
    await user.type(screen.getByLabelText("Default share for Grace"), "40");
    // One asset is split by units instead, leaving one unallocated.
    await user.selectOptions(screen.getByLabelText("Delivery van allocation type"), "quantity");
    const vanShare = (name: string) => screen.getByLabelText(`Delivery van allocation for ${name}`);
    await user.clear(vanShare("Ada"));
    await user.type(vanShare("Ada"), "2");
    await user.clear(vanShare("Grace"));
    expect(screen.getByText("1 units remain unallocated.")).toBeInTheDocument();
    await next(user);

    // Conditions
    const guardians = screen.getByLabelText(/Guardians required/);
    await user.clear(guardians);
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await user.type(guardians, "2");
    await next(user);

    // Review
    expect(screen.getByText("Business: Acme Ltd")).toBeInTheDocument();
    const assets = within(screen.getByRole("list", { name: "Assets in this plan" }));
    expect(
      assets.getByText("Founder shares: Company shares, 50.5% owned, 1,250,000.50 USD"),
    ).toBeInTheDocument();
    expect(assets.getByText(/Delivery van: Equipment, 3 units/)).toBeInTheDocument();
    const people = within(screen.getByRole("list", { name: "Successors in this plan" }));
    expect(people.getByText(new RegExp(`Ada \\(60% by default\\), Partner.*${successorWallet}`))).toBeInTheDocument();
    expect(people.getByText(/Grace \(40% by default\).*no wallet provided/)).toBeInTheDocument();
    expect(screen.getByText(/Condition: owner_death;.*guardian approvals: 2/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Submit plan" }));
    expect(await screen.findByText(/Plan submitted for review \(plan-1\)/)).toBeInTheDocument();
    expect(sent("POST", "/succession-plans")[0].body).toMatchObject({
      businessId: "business-1",
      assets: ["asset-1", "asset-2"],
      condition: "owner_death",
      guardianCount: 2,
      successors: [
        { name: "Ada", email: "Ada@example.com", wallet: successorWallet, relationship: "Partner", allocation: 60 },
        { name: "Grace", allocation: 40 },
      ],
    });
    // Every asset is sent with an explicit split over the submitted successors.
    const plan = sent("POST", "/succession-plans")[0].body as {
      successors: { id: string }[];
      assetAllocations: unknown;
    };
    const [ada, grace] = plan.successors.map((successor) => successor.id);
    expect(plan.assetAllocations).toEqual({
      "asset-1": { mode: "percentage", amounts: { [ada]: 60, [grace]: 40 } },
      "asset-2": { mode: "quantity", amounts: { [ada]: 2, [grace]: 0 } },
    });
    expect(sent("DELETE", "/succession-draft")).toHaveLength(1);

    expect(await screen.findByText("Invited, awaiting response")).toBeInTheDocument();
    expect(screen.getByText("Not invited")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "View plan details" })).toHaveAttribute(
      "href",
      "/asset-owner/business-plans/plan-1",
    );
  });

  it("searches, filters and explains assets that cannot be selected", async () => {
    const user = userEvent.setup();
    await start(user);
    expect(await screen.findByLabelText("Warehouse")).toBeDisabled();
    expect(screen.getByText(/Not eligible: Already assigned to another plan/)).toBeInTheDocument();
    expect(
      screen.getByText("Assigned to business succession plan 12345678 (submitted)"),
    ).toBeInTheDocument();
    expect(screen.getByText("Refrigerated")).toBeInTheDocument();

    await user.type(screen.getByLabelText("Search assets"), "refrig");
    expect(screen.getByLabelText("Delivery van")).toBeInTheDocument();
    expect(screen.queryByLabelText("Founder shares")).not.toBeInTheDocument();
    await user.clear(screen.getByLabelText("Search assets"));

    await user.selectOptions(screen.getByLabelText("Filter by category"), "property");
    expect(screen.getAllByRole("checkbox")).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: "Eligible only" }));
    expect(screen.getByText("No assets match your search and filters.")).toBeInTheDocument();
  });

  it("resumes a saved draft and makes the owner drop assets that became unavailable", async () => {
    draft = {
      businessId: "business-1",
      assets: ["asset-1", "asset-3", "archived"],
      successors: [
        { name: "Ada", email: "ada@example.com", wallet: "", relationship: "Partner", allocation: 100 },
      ],
      condition: "incapacity",
      guardianCount: 3,
    };
    const user = userEvent.setup();
    await start(user);
    expect(await screen.findByText("Your saved draft was loaded.")).toBeInTheDocument();
    expect(screen.getByLabelText("Founder shares")).toBeChecked();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Remove unavailable assets" }));
    await next(user);
    expect(screen.getByLabelText("Successor 1 name")).toHaveValue("Ada");
    await next(user);
    await next(user);
    expect(screen.getByLabelText(/Guardians required/)).toHaveValue(3);

    // Going back keeps the selection, and saving stores all of it.
    for (let i = 0; i < 3; i++) await user.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByLabelText("Founder shares")).toBeChecked();
    await user.click(screen.getByRole("button", { name: "Save draft" }));
    expect(await screen.findByText("Draft saved.")).toBeInTheDocument();
    expect(draft).toMatchObject({ assets: ["asset-1"], condition: "incapacity", guardianCount: 3 });
  });

  it("rejects invalid and duplicate successors, and removes them", async () => {
    const user = userEvent.setup();
    await start(user);
    await user.click(await screen.findByLabelText("Founder shares"));
    await next(user);
    expect(screen.getByRole("button", { name: "Remove successor 1" })).toBeDisabled();

    await fillSuccessor(user, 1, "Ada", "ada@example");
    await user.type(screen.getByLabelText("Successor 1 wallet"), "GBAD");
    await user.tab();
    expect(screen.getByText("Enter a valid email address.")).toBeInTheDocument();
    expect(screen.getByText(/Enter a valid Stellar wallet address/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();

    await user.type(screen.getByLabelText("Successor 1 email"), ".com");
    await user.clear(screen.getByLabelText("Successor 1 wallet"));
    await user.type(screen.getByLabelText("Successor 1 wallet"), successorWallet);
    await user.click(screen.getByRole("button", { name: "Add successor" }));
    await fillSuccessor(user, 2, "Ada again", "ADA@example.com");
    await user.type(screen.getByLabelText("Successor 2 wallet"), successorWallet);
    expect(screen.getByText("Another successor already uses this email address.")).toBeInTheDocument();
    expect(screen.getByText("Another successor already uses this wallet address.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();

    await user.click(screen.getByRole("button", { name: "Remove successor 1" }));
    expect(screen.getByLabelText("Successor 1 name")).toHaveValue("Ada again");
    expect(screen.queryByLabelText("Successor 2 name")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
  });

  it("returns to the asset step when the backend finds an asset ineligible", async () => {
    server.use(
      http.post(
        `${BASE}/succession-plans`,
        signed(() =>
          HttpResponse.json(
            {
              error: "Some selected assets cannot be included in this plan.",
              ineligible_assets: [{ id: "asset-1", name: "Founder shares", reason: "The evidence for this asset was rejected" }],
            },
            { status: 422 },
          ),
        ),
      ),
    );
    draft = {
      assets: ["asset-1"],
      successors: [
        { name: "Ada", email: "ada@example.com", wallet: "", relationship: "Partner", allocation: 100 },
      ],
    };
    const user = userEvent.setup();
    await start(user);
    await screen.findByText("Your saved draft was loaded.");
    for (let i = 0; i < 4; i++) await next(user);
    await user.click(screen.getByRole("button", { name: "Submit plan" }));
    expect(
      await screen.findByText("Some selected assets cannot be included in this plan."),
    ).toBeInTheDocument();
    expect(screen.getByText("Step 2 of 6 · Assets")).toBeInTheDocument();
    expect(screen.getByText(/Not eligible: The evidence for this asset was rejected/)).toBeInTheDocument();
    expect(sent("DELETE", "/succession-draft")).toHaveLength(0);
  });

  it("reports loading and saving failures instead of hiding them", async () => {
    let failing = true;
    server.use(
      http.get(
        `${BASE}/assets`,
        signed(() =>
          failing
            ? HttpResponse.json({ error: "Assets are unavailable" }, { status: 503 })
            : HttpResponse.json({ status: "ok", data: [shares] }),
        ),
      ),
      http.put(`${BASE}/succession-draft`, signed(() => new HttpResponse(null, { status: 500 }))),
    );
    const user = userEvent.setup();
    await start(user);
    expect(await screen.findByRole("alert")).toHaveTextContent("Assets are unavailable");
    failing = false;
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByLabelText("Founder shares")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("button", { name: "Save draft" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Save draft" }));
    expect(await screen.findByText(/The draft was not saved/)).toBeInTheDocument();
  });
});
