import { describe, it, expect, beforeEach } from "vitest";
import { http, HttpResponse } from "msw";
import { server } from "../mocks/server";
import { createTestWallet } from "../mocks/businesses";
import { LendingAPI } from "@/app/lib/api/lending";

const getToken = () => "test-token";
let api: LendingAPI;

beforeEach(() => {
  api = new LendingAPI("", getToken);
});

describe("LendingAPI", () => {
  describe("getPoolState", () => {
    it("returns pool state", async () => {
      const state = await api.getPoolState();
      expect(state.utilization_rate).toBe(70);
      expect(state.current_apy).toBe(8.45);
      expect(state.total_deposits).toBe("12500000");
    });

    it("throws on server error", async () => {
      server.use(
        http.get("/api/lending/pool-state", () =>
          HttpResponse.json({ error: "Internal error" }, { status: 500 }),
        ),
      );
      await expect(api.getPoolState()).rejects.toThrow("Internal error");
    });
  });

  describe("getUserShares", () => {
    it("returns user lending data", async () => {
      const data = await api.getUserShares("GXYZ123");
      expect(data.shares).toBe("5240");
      expect(data.total_earnings).toBe("142.50");
    });
  });

  describe("getCurrentRate", () => {
    it("returns current APY", async () => {
      const rate = await api.getCurrentRate();
      expect(rate.apy).toBe(8.45);
    });
  });

  describe("deposit", () => {
    it("sends the signed transaction with the wallet's signature", async () => {
      const wallet = createTestWallet();
      let body = "";
      let headers = new Headers();
      server.use(
        http.post("/api/lending/deposit", async ({ request }) => {
          headers = request.headers;
          body = await request.text();
          return HttpResponse.json({ tx_hash: "h", amount: "1000", shares: "990", status: "COMPLETED" });
        }),
      );
      const result = await api.deposit("1000", "signed-xdr", wallet);
      expect(result).toEqual({ tx_hash: "h", amount: "1000", shares: "990", status: "COMPLETED" });
      expect(JSON.parse(body)).toEqual({ amount: "1000", signed_transaction: "signed-xdr" });
      expect(wallet.signed(headers, body)).toBe(true);
    });

    it("uses the bearer token without a wallet signer", async () => {
      let authorization: string | null = null;
      server.use(
        http.post("/api/lending/deposit", ({ request }) => {
          authorization = request.headers.get("Authorization");
          return HttpResponse.json({ tx_hash: "h" });
        }),
      );
      await api.deposit("1000", "signed-xdr");
      expect(authorization).toBe("Bearer test-token");
    });

    it("reports an unconfirmed transaction as pending", async () => {
      server.use(
        http.post("/api/lending/deposit", () =>
          HttpResponse.json({ tx_hash: "h", amount: "1", shares: "1", status: "PENDING" }, { status: 202 }),
        ),
      );
      expect((await api.deposit("1", "signed-xdr")).status).toBe("PENDING");
    });

    it("throws on insufficient funds", async () => {
      server.use(
        http.post("/api/lending/deposit", () =>
          HttpResponse.json({ error: "Insufficient funds" }, { status: 400 }),
        ),
      );
      await expect(api.deposit("999999999", "signed-xdr")).rejects.toThrow(
        "Insufficient funds",
      );
    });
  });

  describe("withdraw", () => {
    it("returns tx_hash on success", async () => {
      const result = await api.withdraw("500", "signed-xdr");
      expect(result.tx_hash).toContain("500");
    });

    it("throws when shares exceed balance", async () => {
      server.use(
        http.post("/api/lending/withdraw", () =>
          HttpResponse.json(
            { error: "Insufficient shares" },
            { status: 400 },
          ),
        ),
      );
      await expect(api.withdraw("999999", "signed-xdr")).rejects.toThrow(
        "Insufficient shares",
      );
    });
  });
});
