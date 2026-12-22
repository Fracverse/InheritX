import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const signMessage = vi.fn(async () => "ab".repeat(64));
vi.mock("@/context/WalletContext", () => ({
  useWallet: () => ({
    address: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    signMessage,
  }),
}));

import SuccessorInvitationsPage from "@/app/asset-owner/succession-invitations/page";

const invitation = {
  id: "invite-1",
  status: "pending",
  expires_at: "2099-12-31T00:00:00Z",
  business: "Acme Ltd",
  owner_wallet: "GOWNER",
  successor_name: "Ari Example",
  allocation_bps: 6000,
  condition: "owner_death",
  assets: [{ id: "asset-1", name: "Warehouse shares", category: "shares" }],
};

describe("SuccessorInvitationsPage", () => {
  beforeEach(() => {
    signMessage.mockClear();
    window.history.replaceState(null, "", "#token=" + "a".repeat(64));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith("/respond"))
          return {
            ok: true,
            status: 200,
            json: async () => ({ status: "accepted" }),
          };
        if (url.includes("/aaaaaaaa"))
          return { ok: true, status: 200, json: async () => invitation };
        if (url.includes("/succession-invitations/"))
          return { ok: true, status: 200, json: async () => invitation };
        return { ok: true, status: 200, json: async () => [] };
      }),
    );
  });

  it("shows the inviter, business, assigned assets, expiry, and explicit response actions", async () => {
    render(<SuccessorInvitationsPage />);
    expect(await screen.findByText("Acme Ltd")).toBeTruthy();
    expect(screen.getByText(/Invited by owner wallet GOWNER/)).toBeTruthy();
    expect(screen.getByText("Warehouse shares")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Accept invitation" }),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Decline" })).toBeTruthy();
    expect(screen.getByText(/does not transfer assets/)).toBeTruthy();
  });

  it("records an explicit accept response and removes the action buttons", async () => {
    render(<SuccessorInvitationsPage />);
    fireEvent.click(
      await screen.findByRole("button", { name: "Accept invitation" }),
    );
    expect(
      await screen.findByText(
        "Your acceptance was recorded. This does not transfer asset ownership.",
      ),
    ).toBeTruthy();
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Accept invitation" }),
      ).toBeNull(),
    );
  });

  it("shows expired invitations without allowing acceptance", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        status: 200,
        json: async () => ({
          ...invitation,
          expires_at: "2000-01-01T00:00:00Z",
        }),
      })),
    );
    render(<SuccessorInvitationsPage />);
    expect(await screen.findByText("expired")).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "Accept invitation" }),
    ).toBeNull();
  });
});
