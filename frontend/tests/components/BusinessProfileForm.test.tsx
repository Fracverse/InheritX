import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { delay, http, HttpResponse } from "msw";
import { server } from "../mocks/server";
import { business, createTestWallet, plan } from "../mocks/businesses";

const owner = createTestWallet();
const wallet = { address: owner.address, kit: {}, signMessage: owner.signMessage, openModal: vi.fn() };
const push = vi.fn();
let search = "";
vi.mock("@/context/WalletContext", () => ({ useWallet: () => wallet }));
vi.mock("next/navigation", () => ({
  useRouter: () => ({ push }),
  useSearchParams: () => new URLSearchParams(search),
}));
const getPlans = vi.fn();
vi.mock("@/lib/api/dataSource", () => ({ getPlans: (...args: unknown[]) => getPlans(...args) }));

import BusinessEditorPage from "@/app/asset-owner/businesses/new/page";

type Saved = Record<string, unknown>;
const saves: { method: string; url: string; body: Saved; signed: boolean }[] = [];

function acceptSaves() {
  const save = async ({ request }: { request: Request }) => {
    const text = await request.text();
    saves.push({
      method: request.method,
      url: new URL(request.url).pathname,
      body: JSON.parse(text),
      signed: owner.signed(request.headers, text),
    });
    return HttpResponse.json({ businesses: [{ id: "older" }, { id: "business-new" }] });
  };
  server.use(http.post("*/api/businesses", save), http.put("*/api/businesses/:id", save));
}

const pdf = (name = "certificate.pdf") => new File(["%PDF-1.7"], name, { type: "application/pdf" });

async function fillRequired(user: UserEvent) {
  await user.type(screen.getByLabelText(/Business name/), "Northwind Foods");
  await user.type(screen.getByLabelText(/Owner name/), "Olive Obi");
  await user.type(screen.getByLabelText(/Industry/), "Food production");
  await user.type(screen.getByLabelText(/Registration number/), "NF-100");
  await user.selectOptions(screen.getByLabelText(/Country of registration/), "NG");
  await user.type(screen.getByLabelText(/Business address/), "1 Marina Road");
}

describe("Business profile form", () => {
  beforeEach(() => {
    saves.length = 0;
    search = "";
    push.mockClear();
    getPlans.mockReset().mockResolvedValue([]);
    window.history.replaceState(null, "", "/");
    acceptSaves();
  });

  it("shows what is missing next to each field and sends nothing", async () => {
    const user = userEvent.setup();
    render(<BusinessEditorPage />);
    await user.type(screen.getByLabelText(/Website/), "northwind");
    await user.click(screen.getByRole("button", { name: "Submit for verification" }));

    for (const [label, message] of [
      [/Business name/, "Business name is required."],
      [/Owner name/, "Owner name is required."],
      [/Industry/, "Industry is required."],
      [/Registration number/, "Registration number is required."],
      [/Country of registration/, "Select the country of registration."],
      [/Business address/, "Business address is required."],
      [/Website/, "Enter a full web address, such as https://example.com."],
    ] as const) {
      const field = screen.getByLabelText(label);
      expect(field).toBeInvalid();
      expect(field).toHaveAccessibleDescription(expect.stringContaining(message));
    }
    expect(saves).toHaveLength(0);
  });

  it("creates the profile with its logo and documents, then opens it", async () => {
    const kinds: string[] = [];
    server.use(
      http.post("*/api/business-documents/upload", async ({ request }) => {
        const { kind } = (await request.json()) as { kind: string };
        kinds.push(kind);
        return HttpResponse.json({ document_id: `${kind}-id`, url: "" });
      }),
    );
    const user = userEvent.setup();
    render(<BusinessEditorPage />);
    await fillRequired(user);
    await user.upload(
      screen.getByLabelText("Business logo"),
      new File(["png"], "logo.png", { type: "image/png" }),
    );
    await user.upload(screen.getByLabelText("Registration documents"), pdf());
    expect(await screen.findAllByText("Uploaded")).toHaveLength(2);
    await user.click(screen.getByRole("button", { name: "Submit for verification" }));

    await waitFor(() => expect(push).toHaveBeenCalledWith("/asset-owner/businesses/business-new"));
    expect(kinds.sort()).toEqual(["logo", "registration"]);
    expect(saves).toEqual([
      {
        method: "POST",
        url: "/api/businesses",
        signed: true,
        body: {
          name: "Northwind Foods",
          owner_name: "Olive Obi",
          description: "",
          industry: "Food production",
          registration_number: "NF-100",
          country: "NG",
          address: "1 Marina Road",
          website: "",
          logo_url: "",
          logo_document_id: "logo-id",
          registration_documents: ["registration-id"],
          plan_ids: [],
          status: "pending",
        },
      },
    ]);
  });

  it("saves an incomplete draft, then updates that same draft", async () => {
    const user = userEvent.setup();
    render(<BusinessEditorPage />);
    await user.click(screen.getByRole("button", { name: "Save draft" }));
    expect(screen.getByLabelText(/Business name/)).toBeInvalid();
    expect(saves).toHaveLength(0);

    await user.type(screen.getByLabelText(/Business name/), "Northwind");
    await user.click(screen.getByRole("button", { name: "Save draft" }));
    expect(await screen.findByText(/Draft saved/)).toBeInTheDocument();
    expect(saves[0]).toMatchObject({ method: "POST", body: { name: "Northwind", status: "draft" } });
    // Reloading the page continues the draft.
    expect(window.location.search).toBe("?id=business-new");
    expect(push).not.toHaveBeenCalled();

    await user.type(screen.getByLabelText(/Business name/), " Foods");
    await user.click(screen.getByRole("button", { name: "Save draft" }));
    await waitFor(() => expect(saves).toHaveLength(2));
    expect(saves[1]).toMatchObject({
      method: "PUT",
      url: "/api/businesses/business-new",
      body: { name: "Northwind Foods" },
    });
  });

  it("restores a saved draft for editing and keeps plans linked by others", async () => {
    search = "id=business-1";
    getPlans.mockResolvedValue([{ id: "own-plan", title: "Family plan" }]);
    server.use(
      http.get("*/api/businesses/business-1", () =>
        HttpResponse.json(
          business({
            status: "draft",
            // Stored as a name by earlier versions.
            country: "Nigeria",
            plans: [plan({ id: "linked-plan", kind: "inheritance" }), plan()],
          }),
        ),
      ),
    );
    const user = userEvent.setup();
    render(<BusinessEditorPage />);
    expect(await screen.findByLabelText(/Business name/)).toHaveValue("Northwind Foods");
    expect(screen.getByLabelText(/Country of registration/)).toHaveValue("NG");
    expect(screen.getByText("certificate.pdf")).toBeInTheDocument();

    await user.click(await screen.findByRole("checkbox", { name: "Family plan" }));
    await user.click(screen.getByRole("button", { name: "Submit for verification" }));
    await waitFor(() => expect(push).toHaveBeenCalledWith("/asset-owner/businesses/business-1"));
    expect(saves[0]).toMatchObject({
      method: "PUT",
      url: "/api/businesses/business-1",
      body: {
        registration_documents: ["document-1"],
        plan_ids: ["linked-plan", "own-plan"],
        status: "pending",
      },
    });
  });

  it("does not let a viewer edit", async () => {
    search = "id=business-1";
    server.use(
      http.get("*/api/businesses/business-1", () => HttpResponse.json(business({ can_edit: false }))),
    );
    render(<BusinessEditorPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("not edit it");
    expect(screen.queryByLabelText(/Business name/)).not.toBeInTheDocument();
  });

  it("shows server field errors and keeps the entries", async () => {
    server.use(
      http.post("*/api/businesses", () =>
        HttpResponse.json(
          { error: "Some business details were not accepted", errors: { registration_number: "Already registered." } },
          { status: 400 },
        ),
      ),
    );
    const user = userEvent.setup();
    render(<BusinessEditorPage />);
    await fillRequired(user);
    await user.click(screen.getByRole("button", { name: "Submit for verification" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("details were not accepted");
    const field = screen.getByLabelText(/Registration number/);
    expect(field).toHaveAccessibleDescription(expect.stringContaining("Already registered."));
    expect(field).toHaveValue("NF-100");
  });

  it("reports progress, failure and retry for each document", async () => {
    let fail = true;
    server.use(
      http.post("*/api/business-documents/upload", async () => {
        await delay(50);
        return fail
          ? HttpResponse.json({ error: "Storage is full" }, { status: 400 })
          : HttpResponse.json({ document_id: "document-2", url: "" });
      }),
    );
    const user = userEvent.setup({ applyAccept: false });
    render(<BusinessEditorPage />);
    await user.upload(screen.getByLabelText("Registration documents"), [
      pdf(),
      new File(["x"], "notes.txt", { type: "text/plain" }),
    ]);

    expect(screen.getByText("Choose a PDF, PNG or JPEG file.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry notes.txt" })).not.toBeInTheDocument();
    expect(
      screen.getByRole("progressbar", { name: "Upload progress for certificate.pdf" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save draft" })).toBeDisabled();

    expect(await screen.findByText("Storage is full")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save draft" })).toBeEnabled();

    fail = false;
    await user.click(screen.getByRole("button", { name: "Retry certificate.pdf" }));
    expect(await screen.findByText("Uploaded")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Remove certificate.pdf" }));
    expect(screen.queryByText("certificate.pdf")).not.toBeInTheDocument();
  });
});
