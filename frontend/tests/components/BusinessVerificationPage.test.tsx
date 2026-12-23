import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { wallet } = vi.hoisted(() => ({
  wallet: {
    address: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    signMessage: async () => "ab".repeat(64),
    openModal: () => {},
  },
}));
vi.mock("@/context/WalletContext", () => ({ useWallet: () => wallet }));
vi.mock("next/navigation", () => ({
  useParams: () => ({ businessId: "business-1" }),
}));

import BusinessVerificationPage from "@/app/asset-owner/businesses/[businessId]/verification/page";

const requirement = (document_type: string, label: string, required = true) => ({
  document_type,
  label,
  description: "…",
  required,
});
const base = {
  business_id: "business-1",
  business_name: "Acme Ltd",
  registration_number: "A-1",
  country: "Nigeria",
  status: "not_submitted",
  submitted_at: null,
  reviewed_at: null as string | null,
  feedback: null as string | null,
  requested_documents: [] as string[],
  requirements: [
    requirement("registration_certificate", "Business registration certificate"),
    requirement("ownership_evidence", "Shareholding or ownership evidence"),
    requirement("authorization_document", "Authorization document"),
    requirement("additional_evidence", "Additional evidence", false),
  ],
  missing_documents: ["ownership_evidence"],
  documents: [
    {
      id: "doc-1",
      document_type: "registration_certificate",
      filename: "certificate.pdf",
      content_type: "application/pdf",
      size_bytes: 10,
      uploaded_at: "2026-01-01T00:00:00Z",
    },
  ],
  history: [],
  can_submit_evidence: true,
};

let fetchMock: ReturnType<typeof vi.fn>;
function serve(view: unknown) {
  fetchMock = vi.fn(async () => ({
    ok: true,
    status: 200,
    json: async () => ({ status: "ok", data: view }),
  }));
  vi.stubGlobal("fetch", fetchMock);
}

/** Captures the upload so the test can drive its progress and response. */
class FakeUpload {
  static last: FakeUpload;
  upload: { onprogress?: (event: unknown) => void } = {};
  onload?: () => void;
  status = 0;
  responseText = "";
  url = "";
  body = "";
  constructor() {
    FakeUpload.last = this;
  }
  open(_method: string, url: string) {
    this.url = url;
  }
  setRequestHeader() {}
  send(body: string) {
    this.body = body;
  }
  finish(status: number, body: unknown) {
    this.status = status;
    this.responseText = JSON.stringify(body);
    this.onload?.();
  }
}

const submitButton = (name = "Submit for verification") =>
  screen.getByRole("button", { name }) as HTMLButtonElement;
const choose = (file: File) =>
  fireEvent.change(
    screen.getByLabelText("Upload Shareholding or ownership evidence"),
    { target: { files: [file] } },
  );

beforeEach(() => vi.stubGlobal("XMLHttpRequest", FakeUpload));
afterEach(() => vi.unstubAllGlobals());

describe("BusinessVerificationPage", () => {
  it("shows the backend status, requirements and missing documents", async () => {
    serve(base);
    render(<BusinessVerificationPage />);
    expect(await screen.findByText("Status: Not submitted")).toBeTruthy();
    expect(String(fetchMock.mock.calls[0][0])).toContain(
      "/api/businesses/business-1/verification",
    );
    expect(
      screen.getByRole("heading", { name: "Missing documents" }).nextSibling
        ?.textContent,
    ).toBe("Shareholding or ownership evidence");
    expect(screen.getByRole("button", { name: "certificate.pdf" })).toBeTruthy();
    expect(submitButton().disabled).toBe(true);
  });

  it("uploads with progress and unlocks submission once nothing is missing", async () => {
    serve(base);
    render(<BusinessVerificationPage />);
    await screen.findByText("Status: Not submitted");
    choose(new File(["%PDF-1.7"], "register.pdf", { type: "application/pdf" }));
    await vi.waitFor(() => expect(FakeUpload.last?.body).toBeTruthy());
    const request = FakeUpload.last;
    expect(JSON.parse(request.body)).toEqual({
      document_type: "ownership_evidence",
      filename: "register.pdf",
      content_type: "application/pdf",
      content_base64: btoa("%PDF-1.7"),
    });
    act(() =>
      request.upload.onprogress?.({ lengthComputable: true, loaded: 1, total: 4 }),
    );
    expect(screen.getByText("Uploading 25%")).toBeTruthy();
    await act(async () =>
      request.finish(201, { data: { ...base, missing_documents: [] } }),
    );
    expect(await screen.findByText("register.pdf was uploaded.")).toBeTruthy();
    expect(submitButton().disabled).toBe(false);
  });

  it("rejects unsupported files and shows upload failures", async () => {
    serve(base);
    render(<BusinessVerificationPage />);
    await screen.findByText("Status: Not submitted");
    choose(new File(["x"], "notes.txt", { type: "text/plain" }));
    expect((await screen.findByRole("alert")).textContent).toContain("PDF");
    const before = FakeUpload.last;
    choose(new File(["x"], "fake.pdf", { type: "application/pdf" }));
    await vi.waitFor(() => {
      expect(FakeUpload.last).not.toBe(before);
      expect(FakeUpload.last.body).toBeTruthy();
    });
    await act(async () =>
      FakeUpload.last.finish(415, { error: "Document content does not match" }),
    );
    expect((await screen.findByRole("alert")).textContent).toContain(
      "does not match",
    );
  });

  it("shows feedback and sends the owner's response", async () => {
    serve({
      ...base,
      status: "more_information_required",
      feedback: "The register is out of date.",
      reviewed_at: "2026-01-02T00:00:00Z",
      requested_documents: ["ownership_evidence"],
      missing_documents: [],
    });
    render(<BusinessVerificationPage />);
    expect(await screen.findByText("The register is out of date.")).toBeTruthy();
    fireEvent.change(screen.getByLabelText(/Message to the reviewer/), {
      target: { value: "New register attached" },
    });
    serve({ ...base, status: "submitted", can_submit_evidence: false });
    fireEvent.click(submitButton("Submit response"));
    expect(await screen.findByText("Status: Under review")).toBeTruthy();
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toContain("/verification/submit");
    expect(JSON.parse(init.body)).toEqual({ message: "New register attached" });
    // Nothing can be changed while it is under review.
    expect(screen.queryByLabelText(/^Upload /)).toBeNull();
  });
});
