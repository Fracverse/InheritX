import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type {
  DocumentVersion,
  PlanDocument,
  PlanDocumentsAPI,
} from "@/app/lib/api/planDocuments";
import { DocumentCentre } from "@/components/documents/DocumentCentre";

const WALLET = "GBENEFICIARYWALLET";

function version(overrides: Partial<DocumentVersion> = {}): DocumentVersion {
  return {
    version: 1,
    filename: "deed.pdf",
    content_type: "application/pdf",
    size_bytes: 2048,
    sha256: "ab".repeat(32),
    status: "available",
    failure_reason: null,
    uploaded_by: "GOWNERWALLETADDRESS",
    created_at: "2026-12-22T10:00:00Z",
    ...overrides,
  };
}

function doc(overrides: Partial<PlanDocument> = {}): PlanDocument {
  return {
    id: "d1",
    category: "registration",
    title: "Company registration",
    created_at: "2026-12-22T10:00:00Z",
    access: "owner_only",
    shared_with: [],
    versions: [version()],
    ...overrides,
  };
}

async function open(documents: PlanDocument[], canManage = true) {
  const api = {
    list: vi.fn().mockResolvedValue({ can_manage: canManage, documents }),
    create: vi.fn(),
    addVersion: vi.fn(),
    setAccess: vi.fn(),
    download: vi.fn().mockResolvedValue(undefined),
  };
  const user = userEvent.setup();
  render(
    <DocumentCentre
      api={api as unknown as PlanDocumentsAPI}
      planId="p1"
      shareOptions={[WALLET]}
    />,
  );
  await user.click(screen.getByRole("button", { name: "View documents" }));
  return { api, user };
}

describe("DocumentCentre", () => {
  it("groups documents by category and filters them", async () => {
    const { user } = await open([
      doc(),
      doc({ id: "d2", category: "succession_agreement", title: "Agreement" }),
    ]);
    const registration = await screen.findByRole("region", {
      name: "Registration documents",
    });
    expect(within(registration).getByText("Company registration")).toBeVisible();
    expect(within(registration).queryByText("Agreement")).toBeNull();

    await user.click(
      screen.getByRole("button", { name: "Succession agreements (1)" }),
    );
    expect(screen.getByText("Agreement")).toBeVisible();
    expect(screen.queryByText("Company registration")).toBeNull();
  });

  it("shows versions with their status and only offers available ones", async () => {
    const versions = [
      version({ version: 3, status: "processing" }),
      version({
        version: 2,
        status: "failed",
        failure_reason: "The file could not be stored",
      }),
      version(),
    ];
    const { api, user } = await open([doc({ versions })]);
    expect(await screen.findByText("Processing")).toBeVisible();
    expect(screen.getByText("Failed")).toBeVisible();
    expect(screen.getByText(/could not be stored/)).toBeVisible();
    expect(screen.getByText("Current").closest("li")).toHaveTextContent("v1");

    const downloads = screen.getAllByRole("button", { name: /^Download/ });
    expect(downloads).toHaveLength(1);
    await user.click(downloads[0]);
    expect(api.download).toHaveBeenCalledWith("p1", "d1", versions[2]);
  });

  it("gives viewers no management controls", async () => {
    await open([doc({ access: "shared" })], false);
    expect(await screen.findByText("Shared with you")).toBeVisible();
    for (const name of ["Add document", "New version", "Change access"])
      expect(screen.queryByRole("button", { name })).toBeNull();
  });

  it("shows why access was refused", async () => {
    const { api, user } = await open([doc()]);
    api.download.mockRejectedValue(new Error("You do not have access"));
    await user.click(await screen.findByRole("button", { name: /^Download/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "You do not have access",
    );

    api.list.mockRejectedValue(new Error("No longer shared"));
    await user.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByText("No longer shared")).toBeVisible();
    expect(screen.queryByText("Company registration")).toBeNull();
  });

  it("reports upload progress and adds the result", async () => {
    const { api, user } = await open([]);
    let finish = (_: PlanDocument) => {};
    api.create.mockImplementation((_plan, _file, _fields, onStage) => {
      onStage("processing");
      return new Promise((resolve) => (finish = resolve));
    });
    await user.click(
      await screen.findByRole("button", { name: "Add document" }),
    );
    await user.type(screen.getByLabelText("Title"), "New deed");
    await user.selectOptions(
      screen.getByLabelText("Category"),
      "ownership_evidence",
    );
    await user.upload(
      screen.getByLabelText(/^File/),
      new File(["%PDF-"], "deed.pdf"),
    );
    await user.click(screen.getByRole("checkbox"));
    await user.click(screen.getByRole("button", { name: "Upload document" }));

    expect(screen.getByRole("status")).toHaveTextContent(
      "Uploading and processing",
    );
    expect(api.create.mock.calls[0][2]).toEqual({
      category: "ownership_evidence",
      title: "New deed",
      shared_with: [WALLET],
    });
    finish(doc({ title: "New deed", category: "ownership_evidence" }));
    expect(await screen.findByText("New deed")).toBeVisible();
    expect(api.list).toHaveBeenCalledTimes(1);
  });

  it("lets the owner revoke access", async () => {
    const { api, user } = await open([
      doc({ access: "shared", shared_with: ["GFORMERBENEFICIARY"] }),
    ]);
    api.setAccess.mockResolvedValue(doc());
    expect(await screen.findByText("Shared with 1 wallet")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Change access" }));
    await user.click(screen.getAllByRole("checkbox")[0]);
    await user.click(screen.getByRole("button", { name: "Save access" }));
    expect(api.setAccess).toHaveBeenCalledWith("p1", "d1", []);
    expect(await screen.findByText("Owner only")).toBeVisible();
  });
});
