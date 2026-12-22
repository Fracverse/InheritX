import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const signMessage = vi.fn(async () => "ab".repeat(64));
vi.mock("next/navigation", () => ({ useRouter: () => ({ push: vi.fn() }) }));
vi.mock("@/context/WalletContext", () => ({ useWallet: () => ({ address: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF", signMessage }) }));

import BusinessPlanWizardPage from "@/app/asset-owner/business-plans/new/page";

describe("BusinessPlanWizardPage", () => {
  beforeEach(() => {
    signMessage.mockClear();
    vi.stubGlobal("fetch", vi.fn(async () => ({ ok: true, status: 200, json: async () => ({ businesses: [{ id: "business-1", name: "Acme Ltd" }], assets: [] }) })));
  });

  it("shows six steps and validates business selection before continuing", async () => {
    render(<BusinessPlanWizardPage />);
    expect(screen.getByText("Step 1 of 6 · Business")).toBeTruthy();
    const continueButton = screen.getByRole("button", { name: "Continue" });
    expect((continueButton as HTMLButtonElement).disabled).toBe(true);
    await waitFor(() => expect(screen.getByRole("option", { name: "Acme Ltd" })).toBeTruthy());
    const select = screen.getByLabelText("Registered business");
    fireEvent.change(select, { target: { value: "business-1" } });
    expect((continueButton as HTMLButtonElement).disabled).toBe(false);
  });

  it("retains the draft when navigating back and forward", async () => {
    render(<BusinessPlanWizardPage />);
    await waitFor(() => expect(screen.getByRole("option", { name: "Acme Ltd" })).toBeTruthy());
    fireEvent.change(screen.getByLabelText("Registered business"), { target: { value: "business-1" } });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(screen.getByText("Step 2 of 6 · Assets")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect((screen.getByLabelText("Registered business") as HTMLSelectElement).value).toBe("business-1");
  });
});
