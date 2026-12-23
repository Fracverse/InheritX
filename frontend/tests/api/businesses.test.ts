import { describe, expect, it, vi } from "vitest";
import { http, HttpResponse } from "msw";
import { server } from "../mocks/server";
import { createTestWallet } from "../mocks/businesses";
import {
  businessLogoUrl,
  getBusiness,
  onBusinessChange,
  saveBusiness,
  uploadBusinessDocument,
  validateBusinessDocument,
  type SaveBusinessRequest,
} from "@/app/lib/api/businesses";
import { countryName, toCountryCode } from "@/app/lib/countries";

const wallet = createTestWallet();
const file = (type: string, name = "file") => new File(["contents"], name, { type });

describe("business requests", () => {
  it("signs the exact body it uploads and reports progress", async () => {
    let signed = false;
    let body: Record<string, string> = {};
    server.use(
      http.post("*/api/business-documents/upload", async ({ request }) => {
        const text = await request.text();
        signed = wallet.signed(request.headers, text);
        body = JSON.parse(text);
        return HttpResponse.json({ document_id: "document-1" });
      }),
    );
    const progress = vi.fn();
    const id = await uploadBusinessDocument(
      wallet,
      "logo",
      file("image/png", "logo.png"),
      progress,
    );
    expect(id).toBe("document-1");
    expect(signed).toBe(true);
    expect(body).toEqual({
      kind: "logo",
      filename: "logo.png",
      content_type: "image/png",
      content_base64: btoa("contents"),
    });
    expect(progress).toHaveBeenLastCalledWith(100);
  });

  it("keeps the server's explanation of a failure", async () => {
    server.use(
      http.get("*/api/businesses/:id/overview", () =>
        HttpResponse.json({ error: "Business not found" }, { status: 404 }),
      ),
    );
    await expect(getBusiness(wallet, "x")).rejects.toMatchObject({
      message: "Business not found",
      statusCode: 404,
    });
  });

  it("announces a saved profile, but not a failed save", async () => {
    const changed = vi.fn();
    const unsubscribe = onBusinessChange(changed);
    server.use(http.post("*/api/businesses", () => HttpResponse.json({}, { status: 400 })));
    await expect(saveBusiness(wallet, {} as SaveBusinessRequest)).rejects.toThrow();
    expect(changed).not.toHaveBeenCalled();

    server.use(http.post("*/api/businesses", () => HttpResponse.json({ businesses: [{ id: "1" }] })));
    await expect(saveBusiness(wallet, {} as SaveBusinessRequest)).resolves.toBe("1");
    expect(changed).toHaveBeenCalledTimes(1);
    unsubscribe();
  });
});

describe("business helpers", () => {
  it("accepts only supported files", () => {
    expect(validateBusinessDocument("registration", file("application/pdf"))).toBeNull();
    expect(validateBusinessDocument("logo", file("application/pdf"))).toMatch(/PNG or JPEG/);
    expect(validateBusinessDocument("logo", file("image/svg+xml"))).toMatch(/PNG or JPEG/);
    expect(validateBusinessDocument("logo", new File([], "a", { type: "image/png" }))).toMatch(/empty/);
  });

  it("only uses web addresses as a logo", () => {
    expect(businessLogoUrl({ logo_url: "javascript:alert(1)", logo_document_id: null })).toBeNull();
    expect(businessLogoUrl({ logo_url: "https://a.example/l.png", logo_document_id: null })).toBe(
      "https://a.example/l.png",
    );
    expect(businessLogoUrl({ logo_url: "", logo_document_id: "logo-1" })).toMatch(
      /\/api\/kyc\/documents\/logo-1$/,
    );
  });

  it("understands countries stored as codes or names", () => {
    expect(toCountryCode("Nigeria")).toBe("NG");
    expect(toCountryCode("ng")).toBe("NG");
    expect(toCountryCode("Atlantis")).toBe("");
    expect(countryName("NG")).toBe("Nigeria");
    expect(countryName("Atlantis")).toBe("Atlantis");
  });
});
