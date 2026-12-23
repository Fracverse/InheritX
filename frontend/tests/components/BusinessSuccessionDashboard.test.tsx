import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { server } from "../mocks/server";
import { createTestWallet, dashboard, plan } from "../mocks/businesses";

const owner = createTestWallet();
const wallet = {
  address: owner.address as string | null,
  kit: {} as object | null,
  signMessage: vi.fn(owner.signMessage),
  openModal: vi.fn(),
};
vi.mock("@/context/WalletContext", () => ({ useWallet: () => wallet }));

import BusinessSuccessionPage from "@/app/asset-owner/business-succession/page";
import { notifyBusinessChange } from "@/app/lib/api/businesses";
import { useAppStore } from "@/store";

const URL_PATTERN = "*/api/business-succession/dashboard";
const requests: Headers[] = [];
const serve = (body = dashboard()) =>
  server.use(
    http.get(URL_PATTERN, ({ request }) => {
      requests.push(request.headers);
      return HttpResponse.json(body);
    }),
  );

const metric = (label: string) =>
  within(screen.getByRole("region", { name: "Metrics" })).getByText(label).closest("dl")!;

describe("Business Succession dashboard", () => {
  beforeEach(() => {
    requests.length = 0;
    wallet.address = owner.address;
    wallet.kit = {};
    useAppStore.setState({ connectWs: vi.fn(), disconnectWs: vi.fn(), lastPlanEvent: null });
  });

  it("shows the backend's metrics for the signing wallet", async () => {
    serve();
    render(<BusinessSuccessionPage />);
    expect(screen.getByRole("status")).toHaveTextContent("Loading dashboard");
    await screen.findByRole("region", { name: "Metrics" });

    for (const [label, value] of [
      ["Registered businesses", "2"],
      ["Succession plans", "21"],
      ["Draft plans", "3"],
      ["Pending plans", "4"],
      ["Active plans", "5"],
      ["Completed plans", "6"],
      ["Designated successors", "8"],
      ["Registered assets", "9"],
    ]) {
      expect(metric(label)).toHaveTextContent(value);
    }
    expect(requests).toHaveLength(1);
    expect(owner.signed(requests[0])).toBe(true);
  });

  it("links to businesses, plans, pending work and creation", async () => {
    serve();
    render(<BusinessSuccessionPage />);
    const link = async (name: RegExp) => (await screen.findByRole("link", { name })).getAttribute("href");

    expect(await link(/^Northwind Foods.*9 assets/)).toBe("/asset-owner/businesses/business-1");
    expect(await link(/Northwind Foods · Succession plan/)).toBe(
      "/asset-owner/businesses/business-1/plans/plan-1",
    );
    expect(await link(/Complete and submit/)).toBe("/asset-owner/businesses/new?id=business-1");
    expect(await link(/Create plan/)).toBe("/asset-owner/business-plans/new");
    expect(await link(/Register business/)).toBe("/asset-owner/businesses/new");
    expect(screen.getByText("Asset registered: Delivery van")).toBeInTheDocument();
  });

  it("guides a wallet without businesses to register one", async () => {
    serve(dashboard({ businesses: [], plans: [], pending_actions: [], recent_activity: [] }));
    render(<BusinessSuccessionPage />);
    expect(await screen.findByRole("link", { name: "Register a business" })).toHaveAttribute(
      "href",
      "/asset-owner/businesses/new",
    );
    expect(screen.queryByRole("region", { name: "Metrics" })).not.toBeInTheDocument();
  });

  it("guides an owner without plans to create one", async () => {
    serve(dashboard({ plans: [] }));
    render(<BusinessSuccessionPage />);
    expect(await screen.findByText("No succession plans yet")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Create a plan" })).toBeInTheDocument();
  });

  it("reports a failure and recovers on retry", async () => {
    server.use(http.get(URL_PATTERN, () => HttpResponse.json({ error: "Try later" }, { status: 500 })));
    render(<BusinessSuccessionPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Try later");

    serve();
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("region", { name: "Metrics" })).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("loads fresh data after a business or listed plan changes", async () => {
    serve();
    render(<BusinessSuccessionPage />);
    await screen.findByRole("region", { name: "Metrics" });

    serve(dashboard({ businesses: [{ ...dashboard().businesses[0], name: "Renamed Foods" }] }));
    act(() => notifyBusinessChange());
    expect(await screen.findByText("Renamed Foods")).toBeInTheDocument();

    serve(dashboard({ plans: [plan({ stage: "active", business_name: "After event" })] }));
    const event = { event_type: "status", status: "ACTIVE", message: "" };
    act(() => useAppStore.setState({ lastPlanEvent: { ...event, plan_id: "someone-elses" } }));
    act(() => useAppStore.setState({ lastPlanEvent: { ...event, plan_id: "plan-1" } }));
    expect(await screen.findByText(/After event/)).toBeInTheDocument();
    expect(requests).toHaveLength(3);
    // Signatures are single-use, so each request needs its own timestamp.
    expect(new Set(requests.map((headers) => headers.get("X-Timestamp"))).size).toBe(3);
  });

  it("never shows one wallet's data to another", async () => {
    serve();
    const { rerender } = render(<BusinessSuccessionPage />);
    await screen.findByRole("region", { name: "Metrics" });

    server.use(http.get(URL_PATTERN, () => HttpResponse.json({ error: "Nope" }, { status: 403 })));
    wallet.address = createTestWallet().address;
    rerender(<BusinessSuccessionPage />);
    expect(screen.queryByText("Northwind Foods")).not.toBeInTheDocument();
    expect(await screen.findByRole("alert")).toHaveTextContent("Nope");
    expect(screen.queryByText("Northwind Foods")).not.toBeInTheDocument();
  });

  it("asks for a wallet, and signs nothing before the wallet is ready", async () => {
    wallet.address = null;
    wallet.signMessage.mockClear();
    const { rerender } = render(<BusinessSuccessionPage />);
    await userEvent.click(screen.getByRole("button", { name: "Connect wallet" }));
    expect(wallet.openModal).toHaveBeenCalled();

    wallet.address = owner.address;
    wallet.kit = null;
    rerender(<BusinessSuccessionPage />);
    expect(screen.getByRole("status")).toHaveTextContent("Loading dashboard");
    expect(wallet.signMessage).not.toHaveBeenCalled();

    serve();
    wallet.kit = {};
    rerender(<BusinessSuccessionPage />);
    await waitFor(() => expect(screen.getByRole("region", { name: "Metrics" })).toBeInTheDocument());
  });
});
