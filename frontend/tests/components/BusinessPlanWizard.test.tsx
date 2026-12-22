import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { businessAsset } from "../mocks/businessWallet";

const signMessage = vi.fn(async () => "ab".repeat(64));
vi.mock("@/context/WalletContext", () => ({
  useWallet: () => ({
    address: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    signMessage,
  }),
}));

import BusinessPlanWizardPage from "@/app/asset-owner/business-plans/new/page";

describe("BusinessPlanWizardPage", () => {
  beforeEach(() => {
    signMessage.mockClear();
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        status: 200,
        json: async () => ({
          businesses: [{ id: "business-1", name: "Acme Ltd" }],
          data: [businessAsset()],
        }),
      })),
    );
  });

  it("shows six steps and validates business selection before continuing", async () => {
    render(<BusinessPlanWizardPage />);
    expect(screen.getByText("Step 1 of 6 · Business")).toBeTruthy();
    const continueButton = screen.getByRole("button", { name: "Continue" });
    expect((continueButton as HTMLButtonElement).disabled).toBe(true);
    await waitFor(() =>
      expect(screen.getByRole("option", { name: "Acme Ltd" })).toBeTruthy(),
    );
    const select = screen.getByLabelText("Registered business");
    fireEvent.change(select, { target: { value: "business-1" } });
    expect((continueButton as HTMLButtonElement).disabled).toBe(false);
  });

  it("retains the draft when navigating back and forward", async () => {
    render(<BusinessPlanWizardPage />);
    await waitFor(() =>
      expect(screen.getByRole("option", { name: "Acme Ltd" })).toBeTruthy(),
    );
    fireEvent.change(screen.getByLabelText("Registered business"), {
      target: { value: "business-1" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(screen.getByText("Step 2 of 6 · Assets")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(
      (screen.getByLabelText("Registered business") as HTMLSelectElement).value,
    ).toBe("business-1");
  });

  it("validates a per-asset quantity split and reports unallocated units", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/assets"))
          return {
            ok: true,
            status: 200,
            json: async () => ({
              data: [
                businessAsset({
                  name: "Warehouse shares",
                  ownership_share_bps: null,
                  quantity: "3.0000000",
                }),
              ],
            }),
          };
        return {
          ok: true,
          status: 200,
          json: async () => ({
            businesses: [{ id: "business-1", name: "Acme Ltd" }],
          }),
        };
      }),
    );
    render(<BusinessPlanWizardPage />);
    await waitFor(() =>
      expect(screen.getByRole("option", { name: "Acme Ltd" })).toBeTruthy(),
    );
    fireEvent.change(screen.getByLabelText("Registered business"), {
      target: { value: "business-1" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await waitFor(() =>
      expect(screen.getByText(/3 units/)).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    fireEvent.change(screen.getByLabelText("Successor 1 name"), {
      target: { value: "Ari Example" },
    });
    fireEvent.change(screen.getByLabelText("Successor 1 email"), {
      target: { value: "ari@example.test" },
    });
    fireEvent.change(screen.getByLabelText("Successor 1 relationship"), {
      target: { value: "Partner" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    fireEvent.change(
      screen.getByLabelText("Warehouse shares allocation type"),
      { target: { value: "quantity" } },
    );
    fireEvent.change(
      screen.getByLabelText("Warehouse shares allocation for Ari Example"),
      { target: { value: "2" } },
    );
    expect(screen.getByText("1 units remain unallocated.")).toBeTruthy();
    expect(
      (screen.getByRole("button", { name: "Continue" }) as HTMLButtonElement)
        .disabled,
    ).toBe(false);
  });

  it("blocks unsupported condition combinations until a valid schedule is selected", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/assets"))
          return {
            ok: true,
            status: 200,
            json: async () => ({
              data: [
                businessAsset({
                  name: "Warehouse shares",
                  ownership_share_bps: null,
                  quantity: "3.0000000",
                }),
              ],
            }),
          };
        return {
          ok: true,
          status: 200,
          json: async () => ({
            businesses: [{ id: "business-1", name: "Acme Ltd" }],
          }),
        };
      }),
    );
    render(<BusinessPlanWizardPage />);
    await waitFor(() =>
      expect(screen.getByRole("option", { name: "Acme Ltd" })).toBeTruthy(),
    );
    fireEvent.change(screen.getByLabelText("Registered business"), {
      target: { value: "business-1" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await waitFor(() =>
      expect(screen.getByText(/3 units/)).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    fireEvent.change(screen.getByLabelText("Successor 1 name"), {
      target: { value: "Ari Example" },
    });
    fireEvent.change(screen.getByLabelText("Successor 1 email"), {
      target: { value: "ari@example.test" },
    });
    fireEvent.change(screen.getByLabelText("Successor 1 relationship"), {
      target: { value: "Partner" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    fireEvent.change(screen.getByLabelText("Trigger type"), {
      target: { value: "scheduled" },
    });
    expect(
      (screen.getByRole("button", { name: "Continue" }) as HTMLButtonElement)
        .disabled,
    ).toBe(true);
    fireEvent.change(screen.getByLabelText("Succession date"), {
      target: { value: "2099-12-31" },
    });
    expect(
      (screen.getByRole("button", { name: "Continue" }) as HTMLButtonElement)
        .disabled,
    ).toBe(false);
  });
});
