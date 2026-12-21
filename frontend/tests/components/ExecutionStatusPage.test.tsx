import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { server } from "../mocks/server";
import { apiClient } from "@/app/lib/api/client";
import type { ExecutionStatus, ExecutionTransfer } from "@/app/lib/api/plans";
import ExecutionStatusPage from "@/app/asset-owner/plans/[planId]/execution/page";

vi.mock("next/navigation", () => ({ useParams: () => ({ planId: "plan_1" }) }));

const HASH = "a".repeat(64);
const TRANSFER_HASH = "b".repeat(64);

const transfer = (overrides: Partial<ExecutionTransfer> = {}): ExecutionTransfer => ({
  id: "transfer_1",
  beneficiary_address: "GBENEFICIARYADDRESS",
  amount: "123456789012345678901",
  payout_type: "crypto",
  state: "confirmed",
  transaction_reference: TRANSFER_HASH,
  created_at: "2026-12-20T10:00:00Z",
  confirmed_at: "2026-12-20T10:05:00Z",
  failure: null,
  ...overrides,
});

const executionStatus = (overrides: Partial<ExecutionStatus> = {}): ExecutionStatus => ({
  plan_id: "plan_1",
  plan_status: "CLAIMABLE",
  overall: "in_progress",
  stages: [
    { id: "trigger_evaluation", label: "Trigger evaluation", state: "completed", detail: "Met." },
    { id: "grace_period", label: "Grace period", state: "completed", detail: "Ended." },
    { id: "approvals", label: "Approvals", state: "skipped", detail: "Not needed." },
    { id: "execution", label: "Execution transaction", state: "completed", detail: "Done." },
    { id: "transfers", label: "Asset transfers", state: "pending", detail: "None." },
  ],
  grace_period: { duration_seconds: 86_400, ends_at: "2026-12-19T10:00:00Z", remaining_seconds: 0 },
  approvals: {
    guardians: { collected: 1, required: 2, outstanding: 1 },
    emergency_requests: [
      { request_id: "r1", collected: 1, required: 3, outstanding: 2, created_at: "2026-12-19T10:00:00Z" },
    ],
  },
  assets: [
    { token_address: "USDC", amount: "1000", accrued_yield: "0", outstanding_loaned: "0", eligible: true },
  ],
  transaction: { hash: HASH, confirmed: true, attempts: 1, started_at: null, failure: null },
  transfers: [],
  generated_at: "2026-12-21T10:00:00Z",
  ...overrides,
});

const serve = (status: ExecutionStatus) =>
  server.use(
    http.get("/api/plans/:id/execution-status", () =>
      HttpResponse.json({ status: "ok", data: status })
    )
  );

const section = (name: string) => screen.findByRole("region", { name });

beforeEach(() => {
  (apiClient as unknown as { baseUrl: string }).baseUrl = "";
});

describe("ExecutionStatusPage", () => {
  it("shows the stages, approvals and transaction reference from the backend", async () => {
    serve(executionStatus());
    render(<ExecutionStatusPage />);

    const stages = within(await section("Stages")).getAllByRole("listitem");
    expect(stages[0]).toHaveTextContent("Trigger evaluation");
    expect(stages[0]).toHaveTextContent("Completed");
    expect(stages[2]).toHaveTextContent("Not needed");
    expect(stages[4]).toHaveTextContent("Pending");

    expect(await section("Approvals")).toHaveTextContent("1 of 2 collected");
    expect(await section("Approvals")).toHaveTextContent("2 outstanding");
    expect(await section("Eligible assets")).toHaveTextContent("Eligible for transfer");
    expect(
      within(await section("Execution transaction")).getByRole("link").getAttribute("href")
    ).toContain(HASH);
  });

  it("shows a confirmed transfer as completed, with its reference and exact amount", async () => {
    serve(executionStatus({ overall: "completed", transfers: [transfer()] }));
    render(<ExecutionStatusPage />);

    const transfers = await section("Transfers");
    expect(transfers).toHaveTextContent("Completed");
    expect(transfers).toHaveTextContent("123,456,789,012,345,678,901");
    expect(within(transfers).getByRole("link").getAttribute("href")).toContain(TRANSFER_HASH);
    expect(screen.getByText("All transfers are confirmed")).toBeInTheDocument();
  });

  it.each([
    ["reference", { transaction_reference: null }],
    ["confirmation time", { confirmed_at: null }],
  ])("never reports a transfer as complete without a %s", async (_name, overrides) => {
    const base = executionStatus();
    serve(
      executionStatus({
        overall: "completed",
        stages: base.stages.map((s) => (s.id === "transfers" ? { ...s, state: "completed" } : s)),
        transfers: [transfer(overrides)],
      })
    );
    render(<ExecutionStatusPage />);

    const transfers = await section("Transfers");
    expect(transfers).toHaveTextContent("Awaiting confirmation");
    expect(transfers).not.toHaveTextContent("Completed");
    expect(screen.queryByText("All transfers are confirmed")).not.toBeInTheDocument();
    const stages = within(await section("Stages")).getAllByRole("listitem");
    expect(stages[4]).toHaveTextContent("In progress");
  });

  it("explains a failed transfer and offers support", async () => {
    serve(
      executionStatus({
        overall: "failed",
        transfers: [
          transfer({
            state: "failed",
            transaction_reference: null,
            confirmed_at: null,
            failure: {
              code: "missing_trustline",
              explanation: "The wallet cannot receive this asset.",
              action: "Add a trustline.",
              retry: "support",
            },
          }),
        ],
      })
    );
    render(<ExecutionStatusPage />);

    const transfers = await section("Transfers");
    expect(transfers).toHaveTextContent("Failed");
    expect(transfers).toHaveTextContent("The wallet cannot receive this asset.");
    expect(transfers).toHaveTextContent("Add a trustline.");
    expect(
      within(transfers).getByRole("link", { name: "Contact support" }).getAttribute("href")
    ).toContain("transfer_1");
  });

  it("says when a failed execution will be retried automatically", async () => {
    serve(
      executionStatus({
        overall: "failed",
        transaction: {
          hash: null,
          confirmed: false,
          attempts: 3,
          started_at: null,
          failure: {
            code: "network_error",
            explanation: "The network could not be reached.",
            action: "No funds have moved.",
            retry: "automatic",
          },
        },
      })
    );
    render(<ExecutionStatusPage />);

    const execution = await section("Execution transaction");
    expect(execution).toHaveTextContent("retry this automatically");
    expect(within(execution).queryByRole("link")).not.toBeInTheDocument();
  });

  it("shows an error when the plan does not exist", async () => {
    server.use(
      http.get("/api/plans/:id/execution-status", () =>
        HttpResponse.json({ error: "Plan not found" }, { status: 404 })
      )
    );
    render(<ExecutionStatusPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Plan not found");
  });

  it("keeps the last known status and flags it when a refresh fails", async () => {
    serve(executionStatus());
    render(<ExecutionStatusPage />);
    await section("Stages");

    server.use(
      http.get("/api/plans/:id/execution-status", () =>
        HttpResponse.json({ error: "Forbidden" }, { status: 403 })
      )
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "Refresh" })).toBeEnabled());
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("last known status");
    expect(await section("Stages")).toBeInTheDocument();
  });
});
