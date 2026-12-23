import { describe, expect, it } from "vitest";
import {
  validateAllocations,
  validateBusinessAsset,
  validateBusinessDraft,
  validateBusinessRegistration,
  validateSuccessors,
  validateTriggerSettings,
  type BusinessAssetDraft,
  type BusinessRegistrationDraft,
  type SuccessorDraft,
  type TriggerSettingsDraft,
} from "@/app/lib/validation/businessSuccession";

const WALLET = "GCDFLQR2SGPDRQ473YUJ3Z5Z64BAJOH7EFFF4DC6ZEABSUWNLAR7Q7KJ";
const WALLET_2 = "GDP2PVYRRAB35TQMJ4DPJOV5BBBM6PJUHWKMSTF6YYXUDXUT7BCLCIFE";

const business: BusinessRegistrationDraft = {
  name: "Acme Ltd",
  ownerName: "Ada Obi",
  description: "",
  industry: "Manufacturing",
  registrationNumber: "HRB 12345/B",
  country: "NG",
  address: "1 Marina Road, Lagos",
  website: "",
};

const asset: BusinessAssetDraft = {
  name: "Founder shares",
  description: "",
  category: "company_shares",
  holdingType: "percentage",
  holding: "51.25",
  estimatedValue: "250000.50",
  currency: "USD",
  identifier: "CERT-001",
};

const successor: SuccessorDraft = {
  name: "Bola",
  email: "bola@example.com",
  walletAddress: "",
  relationship: "Co-founder",
};

const trigger: TriggerSettingsDraft = {
  conditions: ["inactivity"],
  inactivityDays: "180",
  triggerDate: "",
  gracePeriodDays: "30",
  guardians: [],
  guardianThreshold: "",
};

describe("validateBusinessRegistration", () => {
  it("accepts a complete registration", () => {
    expect(validateBusinessRegistration(business)).toEqual({ isValid: true, errors: {} });
  });

  it("requires every mandatory field", () => {
    const { errors } = validateBusinessRegistration({
      name: " ",
      ownerName: "",
      description: "",
      industry: "",
      registrationNumber: "",
      country: "",
      address: "",
      website: "",
    });
    expect(Object.keys(errors).sort()).toEqual([
      "address",
      "country",
      "industry",
      "name",
      "ownerName",
      "registrationNumber",
    ]);
  });

  it("limits names to the backend's 120 characters", () => {
    const name = (length: number) =>
      validateBusinessRegistration({ ...business, name: "😀".repeat(length) }).isValid;
    expect(name(120)).toBe(true);
    expect(name(121)).toBe(false);
  });

  it("rejects malformed registration numbers", () => {
    expect(
      validateBusinessRegistration({ ...business, registrationNumber: "<12345>" }).errors,
    ).toHaveProperty("registrationNumber");
  });

  it.each(["example.com", "ftp://example.com", "javascript:alert(1)", "https://localhost"])(
    "rejects the website %s",
    (website) => {
      expect(validateBusinessRegistration({ ...business, website }).errors).toHaveProperty(
        "website",
      );
    },
  );

  it("accepts an https website", () => {
    const website = "https://www.example.com/about";
    expect(validateBusinessRegistration({ ...business, website }).isValid).toBe(true);
  });
});

describe("validateBusinessDraft", () => {
  const blank = Object.fromEntries(
    Object.keys(business).map((key) => [key, ""]),
  ) as unknown as BusinessRegistrationDraft;

  it("only needs a name", () => {
    expect(validateBusinessDraft({ ...blank, name: "Acme" }).isValid).toBe(true);
    expect(Object.keys(validateBusinessDraft(blank).errors)).toEqual(["name"]);
  });

  it("still checks what has been filled in", () => {
    const { errors } = validateBusinessDraft({
      ...blank,
      name: "Acme",
      website: "acme",
      registrationNumber: "#1",
    });
    expect(Object.keys(errors).sort()).toEqual(["registrationNumber", "website"]);
  });
});

describe("validateBusinessAsset", () => {
  it("accepts percentage and quantity holdings", () => {
    expect(validateBusinessAsset(asset).isValid).toBe(true);
    expect(
      validateBusinessAsset({ ...asset, holdingType: "quantity", holding: "1500" }).isValid,
    ).toBe(true);
  });

  it.each(["", "0", "-5", "100.01", "1e1", "0x10", "10.123", "abc"])(
    "rejects the ownership percentage %j",
    (holding) => {
      expect(validateBusinessAsset({ ...asset, holding }).errors).toHaveProperty("holding");
    },
  );

  it("rejects invalid quantities, values, currencies and categories", () => {
    const { errors } = validateBusinessAsset({
      ...asset,
      category: "",
      holdingType: "quantity",
      holding: "0",
      estimatedValue: "1,000",
      currency: "$",
      identifier: "",
    });
    expect(Object.keys(errors).sort()).toEqual([
      "category",
      "currency",
      "estimatedValue",
      "holding",
      "identifier",
    ]);
  });
});

describe("validateSuccessors", () => {
  it("accepts a successor without a wallet", () => {
    expect(validateSuccessors([successor]).isValid).toBe(true);
  });

  it("requires between 1 and 10 successors", () => {
    const many = Array.from({ length: 11 }, (_, i) => ({
      ...successor,
      email: `s${i}@example.com`,
    }));
    expect(validateSuccessors([]).errors).toHaveProperty("successors");
    expect(validateSuccessors(many.slice(1)).isValid).toBe(true);
    expect(validateSuccessors(many).errors).toHaveProperty("successors");
  });

  it("rejects invalid details", () => {
    const { errors } = validateSuccessors([
      { name: "", email: "bola@example", walletAddress: "GABC", relationship: "" },
    ]);
    expect(Object.keys(errors).sort()).toEqual([
      "successors.0.email",
      "successors.0.name",
      "successors.0.relationship",
      "successors.0.walletAddress",
    ]);
  });

  it("flags duplicate emails (ignoring case) and wallets on the later row", () => {
    const { errors } = validateSuccessors([
      { ...successor, walletAddress: WALLET },
      { ...successor, email: " BOLA@example.com ", walletAddress: WALLET },
    ]);
    expect(Object.keys(errors).sort()).toEqual([
      "successors.1.email",
      "successors.1.walletAddress",
    ]);
  });
});

describe("validateAllocations", () => {
  const assets = [
    { id: "a1", name: "Shares" },
    { id: "a2", name: "Patent" },
  ];
  const row = (assetId: string, successorId: string, percentage: string) => ({
    assetId,
    successorId,
    percentage,
  });

  it("accepts totals of exactly 100% without rounding drift", () => {
    expect(
      validateAllocations(
        [
          row("a1", "s1", "33.33"),
          row("a1", "s2", "33.33"),
          row("a1", "s3", "33.34"),
          row("a2", "s1", "100"),
        ],
        assets,
        ["s1", "s2", "s3"],
      ),
    ).toEqual({ isValid: true, errors: {} });
  });

  it("reports under-, over- and un-allocated assets separately", () => {
    const { errors } = validateAllocations([row("a1", "s1", "99.99")], assets, ["s1"]);
    expect(errors["allocationTotals.a1"]).toContain("99.99%");
    expect(errors["allocationTotals.a2"]).toContain("0%");
    expect(
      validateAllocations(
        [row("a1", "s1", "60"), row("a1", "s2", "60")],
        assets.slice(0, 1),
        ["s1", "s2"],
      ).errors["allocationTotals.a1"],
    ).toContain("120%");
  });

  it("rejects duplicate, removed and invalid rows", () => {
    const { errors } = validateAllocations(
      [
        row("a1", "s1", "50"),
        row("a1", "s1", "50"),
        row("gone", "s1", "100"),
        row("a2", "gone", "100"),
        row("a2", "s1", "-1"),
      ],
      assets,
      ["s1"],
    );
    expect(Object.keys(errors).sort()).toEqual([
      "allocations.1.successorId",
      "allocations.2.assetId",
      "allocations.3.successorId",
      "allocations.4.percentage",
    ]);
  });

  it("requires an asset", () => {
    expect(validateAllocations([], [], []).errors).toHaveProperty("allocations");
  });
});

describe("validateTriggerSettings", () => {
  const now = new Date(2026, 11, 22, 23, 30);

  it("accepts inactivity settings and ignores unselected conditions", () => {
    expect(validateTriggerSettings({ ...trigger, triggerDate: "nonsense" }, now)).toEqual({
      isValid: true,
      errors: {},
    });
  });

  it("requires a supported condition", () => {
    expect(validateTriggerSettings({ ...trigger, conditions: [] }).errors).toHaveProperty(
      "conditions",
    );
    expect(
      validateTriggerSettings({ ...trigger, conditions: ["oracle" as "manual"] }).errors,
    ).toHaveProperty("conditions");
  });

  it.each([
    ["6", false],
    ["7", true],
    ["1825", true],
    ["1826", false],
    ["30.5", false],
    ["", false],
  ])("checks a grace period of %j days against the contract limits", (days, valid) => {
    expect(validateTriggerSettings({ ...trigger, gracePeriodDays: days }).isValid).toBe(valid);
  });

  it.each([
    ["2026-12-22", false],
    ["2026-12-23", true],
    ["2027-02-31", false],
    ["", false],
  ])("checks the succession date %j", (triggerDate, valid) => {
    expect(
      validateTriggerSettings({ ...trigger, conditions: ["time"], triggerDate }, now).isValid,
    ).toBe(valid);
  });

  it("rejects impossible guardian settings", () => {
    const guardians = [WALLET, WALLET_2];
    const check = (overrides: Partial<TriggerSettingsDraft>) =>
      validateTriggerSettings({ ...trigger, ...overrides }).errors;

    expect(check({ guardians, guardianThreshold: "2" })).toEqual({});
    expect(check({ guardians, guardianThreshold: "3" })).toHaveProperty("guardianThreshold");
    expect(check({ guardians, guardianThreshold: "0" })).toHaveProperty("guardianThreshold");
    expect(check({ guardians: [WALLET, WALLET], guardianThreshold: "1" })).toHaveProperty([
      "guardians.1",
    ]);
    expect(check({ guardians: Array(6).fill(WALLET), guardianThreshold: "1" })).toHaveProperty(
      "guardians",
    );
  });
});
