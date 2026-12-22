import { describe, expect, it } from "vitest";
import { validateBusinessProfile } from "@/app/lib/api/businesses";

const validProfile = {
  name: "Northwind Foods",
  industry: "Food production",
  country: "Nigeria",
  website: "https://northwind.example",
  logo_url: "",
  registration_documents: [],
};

describe("validateBusinessProfile", () => {
  it("accepts a complete profile with a secure website URL", () => {
    expect(validateBusinessProfile(validProfile)).toEqual([]);
  });

  it("reports each missing required field", () => {
    expect(validateBusinessProfile({ ...validProfile, name: " ", industry: "", country: "" })).toEqual([
      "Business name is required.",
      "Industry is required.",
      "Country of registration is required.",
    ]);
  });

  it("rejects unsafe external URLs and too many registration documents", () => {
    expect(validateBusinessProfile({ ...validProfile, website: "javascript:alert(1)", registration_documents: Array(11).fill("id") })).toEqual([
      "Website must use an HTTP or HTTPS URL.",
      "Upload no more than 10 registration documents.",
    ]);
  });
});
