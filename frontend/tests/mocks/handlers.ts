/**
 * MSW request handlers — mock all API endpoints used by the app
 * Now with filtering, sorting, and search support
 */
import { http, HttpResponse } from "msw";
import { parseQueryParams, applyQueryParams } from "@/lib/api/filtering";
import {
  mockPlans,
  mockClaims,
  mockMessages,
  mockContacts,
  mockWillDocuments,
  mockAuditLogs,
} from "./data";
import { notificationService } from "@/lib/notifications";

// ─── Plans ────────────────────────────────────────────────────────────────────

export const plansHandlers = [
  // List plans with filtering, sorting, and search
  http.get("/api/plans", ({ request }) => {
    const url = new URL(request.url);
    const params = parseQueryParams(url.searchParams);

    // Support both owner and owner_address parameters for filtering
    if (params.filters) {
      if (params.filters.owner && !params.filters.owner_address) {
        params.filters.owner_address = params.filters.owner;
        delete params.filters.owner;
      }
    }

    const result = applyQueryParams(mockPlans, params, [
      "name",
      "status",
      "type",
      "owner_address",
    ]);

    return HttpResponse.json({
      status: "ok",
      data: result.data,
      pagination: {
        total: result.total,
        page: result.page,
        limit: result.limit,
        totalPages: result.totalPages,
      },
      filters: result.filters,
      sort: result.sort,
    });
  }),

  // Create plan — matches the Axum POST /api/plans signature
  http.post("/api/plans", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;

    // Validate required fields
    if (!body.owner || (body.owner as string).trim() === "") {
      return HttpResponse.json(
        { error: "Owner address cannot be empty" },
        { status: 400 }
      );
    }
    if (!body.token || (body.token as string).trim() === "") {
      return HttpResponse.json(
        { error: "Token address cannot be empty" },
        { status: 400 }
      );
    }
    if ((body.amount as number) < 0) {
      return HttpResponse.json(
        { error: "Amount must be non-negative" },
        { status: 400 }
      );
    }
    if (!body.grace_period || (body.grace_period as number) === 0) {
      return HttpResponse.json(
        { error: "Grace period must be greater than zero" },
        { status: 400 }
      );
    }
    const beneficiaries = (body.beneficiaries as Array<Record<string, unknown>>) || [];
    if (beneficiaries.length === 0) {
      return HttpResponse.json(
        { error: "Plan must have at least one beneficiary" },
        { status: 400 }
      );
    }

    // Check allocation_bps sum
    const totalBps = beneficiaries.reduce(
      (sum: number, b: Record<string, unknown>) => sum + ((b.allocation_bps as number) || 0),
      0
    );
    if (totalBps !== 10000) {
      return HttpResponse.json(
        { error: `Total allocation_bps must be exactly 10000 (100%), got ${totalBps}` },
        { status: 400 }
      );
    }

    // Build response
    const planId = "plan_inherit_" + Date.now();
    const now = new Date().toISOString();
    const beneficiaryResponses = beneficiaries.map((b, i) => ({
      id: `ben_${planId}_${i}`,
      plan_id: planId,
      wallet_address: b.address as string,
      allocation_bps: b.allocation_bps as number,
      fiat_anchor_info: b.fiat_anchor_info as string || "",
      fiat_daily_limit: "0",
    }));

    return HttpResponse.json(
      {
        id: planId,
        owner_address: body.owner as string,
        token_address: body.token as string,
        amount: String(body.amount ?? "0"),
        grace_period: body.grace_period as number,
        grace_period_seconds: body.grace_period as number,
        earn_yield: (body.earn_yield as boolean) ?? false,
        last_ping: (body.last_ping as number) ?? 0,
        is_active: (body.is_active as boolean) ?? true,
        status: "ACTIVE",
        yield_rate_bps: (body.yield_rate_bps as number) ?? 0,
        accrued_yield: 0,
        created_at: now,
        beneficiaries: beneficiaryResponses,
      },
      { status: 201 }
    );
  }),

  // Ping plan — matches Axum POST /api/plans/ping
  http.post("/api/plans/ping", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;

    if (!body.signature || (body.signature as string).trim() === "") {
      return HttpResponse.json(
        { error: "Invalid signature" },
        { status: 401 }
      );
    }

    const owner = (body.owner as string) || "unknown";
    return HttpResponse.json({
      owner,
      status: "ACTIVE",
      virtual_balance: "1050.75",
    });
  }),

  // Trigger payout — matches Axum POST /api/plans/payout
  http.post("/api/plans/payout", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;

    if (!body.owner || (body.owner as string).trim() === "") {
      return HttpResponse.json(
        { error: "Owner address cannot be empty" },
        { status: 400 }
      );
    }

    // Currently returns 501 in backend, but for mock we return success
    return HttpResponse.json(
      { status: "ok", message: "Payout triggered successfully" },
      { status: 200 }
    );
  }),

  http.get("/api/plans/:id", ({ params }) =>
    HttpResponse.json({
      status: "ok",
      data: mockPlans.find((p) => p.id === params.id) || null,
    })
  ),

  http.get("/api/plans/:planId/inactivity-status", ({ params }) => {
    const planId = params.planId as string;
    const plan = mockPlans.find((p) => p.id === planId);

    if (!plan) {
      return HttpResponse.json(
        { error: "Plan not found" },
        { status: 404 }
      );
    }

    // plan_1 is claimable by default. plan_3 and plan_5 are active.
    const isClaimable = planId === "plan_1" || plan.status === "claimable" || plan.status === "completed";
    const inactivityDays = 30;
    const daysAgo = isClaimable ? 35 : 25;
    const lastPing = Date.now() - daysAgo * 24 * 60 * 60 * 1000;
    const daysUntilClaimable = isClaimable ? 0 : 5;

    return HttpResponse.json({
      status: "ok",
      data: {
        last_ping_timestamp: lastPing,
        inactivity_period_days: inactivityDays,
        days_until_claimable: daysUntilClaimable,
        is_claimable: isClaimable,
      },
    });
  }),

  http.post("/api/plans/:planId/keep-alive", ({ params }) => {
    const plan = mockPlans.find((p) => p.id === params.planId);
    if (!plan) {
      return HttpResponse.json({ error: "Plan not found" }, { status: 404 });
    }
    return HttpResponse.json({ status: "ok", data: plan });
  }),

  http.post("/api/plans/:planId/claim", async ({ params }) => {
    const planId = params.planId as string;
    const plan = mockPlans.find((p) => p.id === planId);
    if (plan) {
      plan.status = "completed";
    }
    return HttpResponse.json({
      status: "ok",
      data: plan,
      message: "Claim transaction processed successfully on-chain.",
    });
  }),

  // Update plan — matches the Axum PUT /api/plans/:id signature
  http.put("/api/plans/:id", async ({ params, request }) => {
    const body = (await request.json()) as Record<string, unknown>;
    const plan = mockPlans.find((p) => p.id === params.id) as
      | Record<string, unknown>
      | undefined;
    if (!plan) {
      return HttpResponse.json({ error: "Plan not found" }, { status: 404 });
    }

    const beneficiaries = (body.beneficiaries as Array<Record<string, unknown>>) || [];
    if (beneficiaries.length > 0) {
      const totalBps = beneficiaries.reduce(
        (sum: number, b: Record<string, unknown>) => sum + ((b.allocation_bps as number) || 0),
        0
      );
      if (totalBps !== 10000) {
        return HttpResponse.json(
          { error: `Total allocation_bps must be exactly 10000 (100%), got ${totalBps}` },
          { status: 400 }
        );
      }

      plan.beneficiaries = beneficiaries.map((b, i) => ({
        id: `ben_${plan.id}_${i}`,
        plan_id: plan.id,
        wallet_address: b.address as string,
        allocation_bps: b.allocation_bps as number,
        fiat_anchor_info: (b.fiat_anchor_info as string) || "",
        fiat_daily_limit: "0",
      }));
    }

    if (body.grace_period !== undefined) {
      plan.grace_period = body.grace_period;
      plan.grace_period_seconds = body.grace_period;
    }
    if (body.earn_yield !== undefined) plan.earn_yield = body.earn_yield;
    if (body.yield_rate_bps !== undefined) plan.yield_rate_bps = body.yield_rate_bps;

    return HttpResponse.json({
      id: plan.id,
      owner_address: plan.owner_address,
      token_address: plan.token_address,
      amount: String(plan.amount ?? "0"),
      grace_period: plan.grace_period ?? 0,
      grace_period_seconds: plan.grace_period_seconds ?? 0,
      earn_yield: plan.earn_yield ?? false,
      last_ping: plan.last_ping ?? 0,
      is_active: plan.is_active ?? true,
      status: plan.status ?? "ACTIVE",
      yield_rate_bps: plan.yield_rate_bps ?? 0,
      accrued_yield: plan.accrued_yield ?? 0,
      created_at: plan.created_at,
      beneficiaries: plan.beneficiaries ?? [],
    });
  }),

  http.post("/api/plans/:id/trigger", ({ params }) => {
    const id = params.id as string;
    const plan = mockPlans.find(p => p.id === id);
    if (plan) {
      plan.status = "triggered";
    }
    triggerStates.set(id, {
      timestamp: new Date().toISOString(),
      freeze_status: "PENDING",
      recall_progress: 0,
      settlement_status: "PENDING",
      outstanding_loans: [
        { pool: "Soroban USDC-LEND", amount: "4,500 USDC", status: "Active" },
        { pool: "Soroban XLM-POOL", amount: "15,000 XLM", status: "Active" }
      ]
    });
    return HttpResponse.json({ status: "ok", message: "Inheritance triggered successfully" });
  }),

  http.post("/api/plans/:id/freeze-loans", ({ params }) => {
    const id = params.id as string;
    const state = triggerStates.get(id) || {
      timestamp: new Date().toISOString(),
      freeze_status: "PENDING",
      recall_progress: 0,
      settlement_status: "PENDING",
      outstanding_loans: [
        { pool: "Soroban USDC-LEND", amount: "4,500 USDC", status: "Active" },
        { pool: "Soroban XLM-POOL", amount: "15,000 XLM", status: "Active" }
      ]
    };
    state.freeze_status = "FROZEN";
    state.outstanding_loans = state.outstanding_loans.map(l => ({ ...l, status: "Frozen" }));
    triggerStates.set(id, state);
    return HttpResponse.json({ status: "ok", message: "Loans frozen successfully" });
  }),

  http.post("/api/plans/:id/recall-loans", ({ params }) => {
    const id = params.id as string;
    const state = triggerStates.get(id);
    if (state) {
      state.recall_progress = 100;
      state.outstanding_loans = state.outstanding_loans.map(l => ({ ...l, status: "Recalled" }));
      triggerStates.set(id, state);
    }
    return HttpResponse.json({ status: "ok", message: "Loans recalled successfully" });
  }),

  http.post("/api/plans/:id/liquidate-settle", ({ params }) => {
    const id = params.id as string;
    const state = triggerStates.get(id);
    if (state) {
      state.settlement_status = "SETTLED";
      const plan = mockPlans.find(p => p.id === id);
      if (plan) {
        plan.status = "claimable";
      }
      triggerStates.set(id, state);
    }
    return HttpResponse.json({ status: "ok", message: "Collateral liquidated and plan settled successfully" });
  }),

  http.get("/api/plans/:id/trigger-info", ({ params }) => {
    const id = params.id as string;
    const state = triggerStates.get(id) || {
      timestamp: null,
      freeze_status: "PENDING",
      recall_progress: 0,
      settlement_status: "PENDING",
      outstanding_loans: [
        { pool: "Soroban USDC-LEND", amount: "4,500 USDC", status: "Active" },
        { pool: "Soroban XLM-POOL", amount: "15,000 XLM", status: "Active" }
      ]
    };
    return HttpResponse.json({ status: "ok", data: state });
  }),
];

// Keep track of trigger states in memory
const triggerStates = new Map<string, {
  timestamp: string | null;
  freeze_status: "PENDING" | "PROCESSING" | "FROZEN";
  recall_progress: number;
  settlement_status: "PENDING" | "PROCESSING" | "LIQUIDATED" | "SETTLED";
  outstanding_loans: Array<{ pool: string; amount: string; status: string }>;
}>();

// ─── Claims ───────────────────────────────────────────────────────────────────

export const claimsHandlers = [
  // List claims with filtering, sorting, and search
  http.get("/api/claims", ({ request }) => {
    const url = new URL(request.url);
    const params = parseQueryParams(url.searchParams);
    
    const result = applyQueryParams(mockClaims, params, [
      "beneficiary_name",
      "status",
      "claim_type",
    ]);

    return HttpResponse.json({
      status: "ok",
      data: result.data,
      pagination: {
        total: result.total,
        page: result.page,
        limit: result.limit,
        totalPages: result.totalPages,
      },
      filters: result.filters,
      sort: result.sort,
    });
  }),

  http.post("/api/claims", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;
    return HttpResponse.json({
      status: "ok",
      data: {
        id: "claim_new",
        ...body,
        submitted_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
    });
  }),
];

// ─── Lending ──────────────────────────────────────────────────────────────────

export const lendingHandlers = [
  http.get("/api/lending/pool-state", () =>
    HttpResponse.json({
      total_deposits: "12500000",
      total_borrowed: "8750000",
      utilization_rate: 70,
      current_apy: 8.45,
      reserve_factor: 10,
    }),
  ),

  http.get("/api/lending/shares/:address", ({ params }) =>
    HttpResponse.json({
      shares: "5240",
      underlying_balance: "5240",
      total_earnings: "142.50",
      deposit_history: [],
    }),
  ),

  http.get("/api/lending/current-rate", () =>
    HttpResponse.json({ apy: 8.45 }),
  ),

  http.post("/api/lending/deposit", async ({ request }) => {
    const body = (await request.json()) as { amount: string; signed_transaction?: string };
    // The backend only relays transactions the wallet has signed.
    if (!body.signed_transaction) {
      return HttpResponse.json({ error: "signed_transaction is required" }, { status: 400 });
    }
    return HttpResponse.json({
      tx_hash: "mock_tx_deposit_" + body.amount,
      amount: body.amount,
      shares: body.amount,
      status: "COMPLETED",
    });
  }),

  http.post("/api/lending/withdraw", async ({ request }) => {
    const body = (await request.json()) as { shares: string; signed_transaction?: string };
    // The backend only relays transactions the wallet has signed.
    if (!body.signed_transaction) {
      return HttpResponse.json({ error: "signed_transaction is required" }, { status: 400 });
    }
    return HttpResponse.json({
      tx_hash: "mock_tx_withdraw_" + body.shares,
      amount: body.shares,
      shares: body.shares,
      status: "COMPLETED",
    });
  }),
];

// ─── Emergency ────────────────────────────────────────────────────────────────

export const emergencyHandlers = [
  http.post("/api/emergency/activate", () =>
    HttpResponse.json({ status: "activated" }),
  ),

  http.post("/api/emergency/contacts", async ({ request }) => {
    const body = (await request.json()) as Record<string, string>;
    return HttpResponse.json({
      id: "contact_1",
      name: body.name,
      email: body.email,
      wallet_address: body.wallet_address,
      added_at: new Date().toISOString(),
    });
  }),

  http.delete("/api/emergency/contacts/:id", () =>
    HttpResponse.json({ success: true }),
  ),

  http.get("/api/emergency/contacts/:planId", ({ params, request }) => {
    const url = new URL(request.url);
    const queryParams = parseQueryParams(url.searchParams);
    
    // Filter by plan_id
    const planContacts = mockContacts.filter((c) => c.plan_id === params.planId);
    
    const result = applyQueryParams(planContacts, queryParams, [
      "name",
      "email",
      "relationship",
    ]);

    return HttpResponse.json({
      status: "ok",
      data: result.data,
      pagination: {
        total: result.total,
        page: result.page,
        limit: result.limit,
        totalPages: result.totalPages,
      },
    });
  }),

  http.post("/api/emergency/guardians", () =>
    HttpResponse.json({ success: true }),
  ),

  http.post("/api/emergency/approve", () =>
    HttpResponse.json({ success: true }),
  ),

  http.post("/api/emergency/revoke", () =>
    HttpResponse.json({ success: true }),
  ),

  http.get("/api/emergency/audit-logs", ({ request }) => {
    const url = new URL(request.url);
    const params = parseQueryParams(url.searchParams);
    
    const result = applyQueryParams(mockAuditLogs, params, [
      "action",
      "entity_type",
      "performed_by",
    ]);

    return HttpResponse.json({
      status: "ok",
      data: result.data,
      pagination: {
        total: result.total,
        page: result.page,
        limit: result.limit,
        totalPages: result.totalPages,
      },
    });
  }),
];

// ─── Messages ─────────────────────────────────────────────────────────────────

export const messagesHandlers = [
  // List messages with filtering, sorting, and search
  http.get("/api/messages", ({ request }) => {
    const url = new URL(request.url);
    const params = parseQueryParams(url.searchParams);
    
    const result = applyQueryParams(mockMessages, params, [
      "title",
      "status",
      "priority",
    ]);

    return HttpResponse.json({
      status: "ok",
      data: result.data,
      pagination: {
        total: result.total,
        page: result.page,
        limit: result.limit,
        totalPages: result.totalPages,
      },
      filters: result.filters,
      sort: result.sort,
    });
  }),

  http.post("/api/messages/create", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;
    return HttpResponse.json({
      id: "msg_1",
      vault_id: body.vault_id,
      title: body.title,
      content_encrypted: "encrypted_content",
      unlock_at: body.unlock_at,
      status: "DRAFT",
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
      beneficiary_ids: body.beneficiary_ids,
    });
  }),

  http.get("/api/messages/:id", ({ params }) =>
    HttpResponse.json({
      id: params.id,
      vault_id: "vault_1",
      title: "Test Message",
      content_encrypted: "encrypted",
      unlock_at: "2025-01-01T00:00:00Z",
      status: "DRAFT",
      created_at: "2024-01-01T00:00:00Z",
      updated_at: "2024-01-01T00:00:00Z",
      beneficiary_ids: ["ben_1"],
    }),
  ),

  http.put("/api/messages/:id", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;
    return HttpResponse.json({ id: "msg_1", ...body });
  }),

  http.post("/api/messages/:id/finalize", () =>
    HttpResponse.json({ success: true }),
  ),

  http.delete("/api/messages/:id", () =>
    HttpResponse.json({ success: true }),
  ),

  http.get("/api/messages/vault/:vaultId", () =>
    HttpResponse.json([]),
  ),

  http.post("/api/messages/:id/unlock", () =>
    HttpResponse.json({ content: "decrypted message content" }),
  ),

  http.get("/api/messages/:id/access-audit", () =>
    HttpResponse.json([]),
  ),
];

// ─── Will Documents ───────────────────────────────────────────────────────────

export const willDocumentsHandlers = [
  http.post("/api/plans/:planId/will/documents/upload", async ({ params, request }) => {
    const body = (await request.json()) as Record<string, unknown>;
    return HttpResponse.json({
      status: "ok",
      data: {
        document_id: "doc_uploaded",
        plan_id: params.planId,
        template_used: body.content_type,
        will_hash: "encrypted-hash",
        generated_at: new Date().toISOString(),
        version: 3,
        filename: body.filename,
        is_encrypted: true,
      },
    }, { status: 201 });
  }),
  http.get("/api/plans/:planId/will/documents", ({ params, request }) => {
    const url = new URL(request.url);
    const queryParams = parseQueryParams(url.searchParams);
    
    // Filter by plan_id
    const planDocs = mockWillDocuments.filter((d) => d.plan_id === params.planId);
    
    const result = applyQueryParams(planDocs, queryParams, [
      "template_used",
      "status",
      "filename",
    ]);

    return HttpResponse.json({
      status: "ok",
      data: result.data,
      pagination: {
        total: result.total,
        page: result.page,
        limit: result.limit,
        totalPages: result.totalPages,
      },
    });
  }),

  http.get("/api/will/documents/:documentId", ({ params }) =>
    HttpResponse.json({
      status: "ok",
      data: {
        document_id: params.documentId,
        plan_id: "plan_1",
        template_used: "standard",
        will_hash: "abc123",
        generated_at: "2024-01-01T00:00:00Z",
        version: 1,
        filename: "will_v1.pdf",
      },
    }),
  ),

  http.get("/api/will/documents/:documentId/verify", () =>
    HttpResponse.json({
      status: "ok",
      data: {
        is_valid: true,
        document_id: "doc_1",
        version: 1,
        hash_match: true,
        message: "Document is valid",
      },
    }),
  ),

  http.post("/api/plans/:planId/will/generate", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;
    return HttpResponse.json({
      status: "ok",
      data: {
        document_id: "doc_new",
        plan_id: "plan_1",
        template_used: "standard",
        will_hash: "newhash",
        generated_at: new Date().toISOString(),
        version: 2,
        filename: "will_v2.pdf",
      },
    });
  }),

  http.get("/api/plans/:planId/will/events", () =>
    HttpResponse.json({ status: "ok", data: [] }),
  ),

  http.get("/api/plans/:planId/will/events/stats", () =>
    HttpResponse.json({
      status: "ok",
      data: {
        plan_id: "plan_1",
        will_created_count: 1,
        will_updated_count: 0,
        will_finalized_count: 0,
        will_signed_count: 0,
        witness_signed_count: 0,
        will_verified_count: 1,
        total_events: 2,
        first_event_at: "2024-01-01T00:00:00Z",
        last_event_at: "2024-01-01T00:00:00Z",
      },
    }),
  ),
];

// ─── Combined ─────────────────────────────────────────────────────────────────

// ─── Notifications ────────────────────────────────────────────────────────────

export const notificationsHandlers = [
  // Send notification
  http.post("/api/notifications/send", async ({ request }) => {
    const body = (await request.json()) as any;
    
    try {
      const results = await notificationService.send(body);
      return HttpResponse.json({
        status: "ok",
        data: results,
      });
    } catch (error) {
      return HttpResponse.json(
        {
          status: "error",
          message: error instanceof Error ? error.message : "Failed to send notification",
        },
        { status: 400 }
      );
    }
  }),

  // Get user notifications
  http.get("/api/notifications", ({ request }) => {
    const url = new URL(request.url);
    const user_id = url.searchParams.get("user_id");
    const type = url.searchParams.get("type") as any;
    const status = url.searchParams.get("status") as any;
    const category = url.searchParams.get("category") as any;

    if (!user_id) {
      return HttpResponse.json(
        { status: "error", message: "user_id required" },
        { status: 400 }
      );
    }

    const notifications = notificationService.getUserNotifications(user_id, {
      type,
      status,
      category,
    });

    return HttpResponse.json({
      status: "ok",
      data: notifications,
    });
  }),

  // Mark notification as read
  http.put("/api/notifications/:id/read", ({ params }) => {
    const success = notificationService.markAsRead(params.id as string);

    if (!success) {
      return HttpResponse.json(
        { status: "error", message: "Notification not found" },
        { status: 404 }
      );
    }

    return HttpResponse.json({
      status: "ok",
      data: { id: params.id, read: true },
    });
  }),

  // Get notification preferences
  http.get("/api/notifications/preferences/:userId", ({ params }) => {
    const prefs = notificationService.getPreferences(params.userId as string);

    return HttpResponse.json({
      status: "ok",
      data: prefs,
    });
  }),

  // Update notification preferences
  http.put("/api/notifications/preferences/:userId", async ({ params, request }) => {
    const body = (await request.json()) as any;
    const prefs = notificationService.updatePreferences(
      params.userId as string,
      body
    );

    return HttpResponse.json({
      status: "ok",
      data: prefs,
    });
  }),

  // Retry failed notification
  http.post("/api/notifications/:id/retry", async ({ params }) => {
    try {
      const result = await notificationService.retry(params.id as string);
      return HttpResponse.json({
        status: "ok",
        data: result,
      });
    } catch (error) {
      return HttpResponse.json(
        {
          status: "error",
          message: error instanceof Error ? error.message : "Failed to retry",
        },
        { status: 400 }
      );
    }
  }),
];

// ─── AI Optimization ──────────────────────────────────────────────────────────

const MOCK_AI_RECOMMENDATION = {
  id: "rec_001",
  planId: 1,
  recommendedAllocations: [
    {
      assetSymbol: "XLM",
      chain: "Stellar",
      currentPercentage: 45,
      recommendedPercentage: 30,
      adjustmentReason: "Reduce concentration risk",
      expectedImpact: "Lower volatility exposure",
    },
    {
      assetSymbol: "USDC",
      chain: "Stellar",
      currentPercentage: 25,
      recommendedPercentage: 35,
      adjustmentReason: "Increase stable allocation",
      expectedImpact: "Improved capital preservation",
    },
    {
      assetSymbol: "BTC",
      chain: "Bitcoin",
      currentPercentage: 20,
      recommendedPercentage: 22,
      adjustmentReason: "Long-term store of value",
      expectedImpact: "Enhanced 10-year value projection",
    },
    {
      assetSymbol: "ETH",
      chain: "Ethereum",
      currentPercentage: 10,
      recommendedPercentage: 13,
      adjustmentReason: "DeFi yield-generating assets",
      expectedImpact: "Additional yield ~4.2% APY",
    },
  ],
  confidenceScore: 87,
  expectedReturn: 14.3,
  riskScore: 42,
  reasoning: "AI-generated optimization based on historical volatility analysis.",
  generatedAt: new Date().toISOString(),
  projectedOutcomes: {
    estimatedValue1Year: 114300,
    estimatedValue5Year: 197600,
    estimatedValue10Year: 389200,
    riskMetrics: {
      volatility: 18.4,
      sharpeRatio: 1.34,
      maxDrawdown: 28.7,
      valueAtRisk: 8.2,
    },
  },
};

export const aiOptimizationHandlers = [
  http.get("/api/ai/optimize/:planId", ({ params }) =>
    HttpResponse.json({ ...MOCK_AI_RECOMMENDATION, planId: Number(params.planId) }),
  ),

  http.post("/api/ai/recommendations/:id/respond", async ({ params, request }) => {
    const body = (await request.json()) as { action: string; reason?: string };
    const status = body.action === "accept" ? "accepted" : "rejected";
    return HttpResponse.json({
      status,
      reason: body.reason,
      appliedAt: new Date().toISOString(),
    });
  }),

  http.post("/api/ai/optimize/:planId/custom", async ({ params, request }) => {
    const body = (await request.json()) as { allocations: unknown[] };
    return HttpResponse.json({
      allocations: body.allocations,
      projectedOutcomes: MOCK_AI_RECOMMENDATION.projectedOutcomes,
      expectedReturn: 12.1,
      riskScore: 38,
    });
  }),
];

// ─── Anchor / Payout Status ──────────────────────────────────────────────

export const anchorHandlers = [
  http.get("/api/anchor/fees", ({ request }) => {
    const currency = new URL(request.url).searchParams.get("currency") || "USD";
    return HttpResponse.json([
      {
        anchor_id: `${currency.toLowerCase()}-anchor`,
        anchor_name: `${currency} Testnet Anchor`,
        currency,
        fee: 1.5,
        fee_currency: "USD",
        sep24_supported: true,
        sep31_supported: true,
      },
    ]);
  }),
  // GET /api/anchor/payout-status — Fetch payout records
  http.get("/api/anchor/payout-status", ({ request }) => {
    const url = new URL(request.url);
    const beneficiaryAddress = url.searchParams.get("beneficiary_address");
    const page = parseInt(url.searchParams.get("page") || "1", 10);
    const pageSize = Math.min(
      Math.max(parseInt(url.searchParams.get("page_size") || "20", 10), 1),
      100
    );

    // Generate mock payout data
    const allPayouts = [
      {
        id: "payout_001",
        plan_id: "plan_inherit_001",
        beneficiary_address: "GBENEFICIARY1ADDRESS",
        amount: "500.00",
        payout_type: "fiat",
        status: "COMPLETED",
        created_at: new Date(Date.now() - 86400000).toISOString(),
      },
      {
        id: "payout_002",
        plan_id: "plan_inherit_002",
        beneficiary_address: "GBENEFICIARY2ADDRESS",
        amount: "1250.50",
        payout_type: "crypto",
        status: "PENDING",
        created_at: new Date(Date.now() - 3600000).toISOString(),
      },
      {
        id: "payout_003",
        plan_id: "plan_inherit_003",
        beneficiary_address: "GBENEFICIARY1ADDRESS",
        amount: "300.25",
        payout_type: "fiat",
        status: "FAILED",
        created_at: new Date(Date.now() - 172800000).toISOString(),
      },
      {
        id: "payout_004",
        plan_id: "plan_inherit_004",
        beneficiary_address: "GBENEFICIARY3ADDRESS",
        amount: "7500.00",
        payout_type: "crypto",
        status: "COMPLETED",
        created_at: new Date(Date.now() - 259200000).toISOString(),
      },
    ];

    // Filter by beneficiary if provided
    let filtered = allPayouts;
    if (beneficiaryAddress) {
      filtered = allPayouts.filter(
        (p) => p.beneficiary_address === beneficiaryAddress
      );
    }

    // Paginate
    const offset = (page - 1) * pageSize;
    const paginated = filtered.slice(offset, offset + pageSize);

    const totalPages = Math.ceil(filtered.length / pageSize);

    return HttpResponse.json({
      data: paginated,
      page,
      page_size: pageSize,
      total: filtered.length,
      total_pages: totalPages,
    });
  }),
];

// ─── Compliance ──────────────────────────────────────────────────────────────

export const complianceHandlers = [
  http.get("/api/compliance/velocity-alerts", () => {
    return HttpResponse.json({
      status: "ok",
      data: [
        {
          id: "alert_vel_1",
          type: "velocity",
          address: "GDRISK7W7YQF4LQRYR6D2AH6FZKBX6E5D3EXAMPLEADDRESS",
          amount: 15,
          asset_code: "XLM",
          event_count: 12,
          threshold: 5,
          window_minutes: 10,
          severity: "high",
          status: "open",
          reason: "High transaction velocity: 12 transfers in 10 minutes",
          created_at: new Date().toISOString(),
        },
      ],
    });
  }),

  http.get("/api/compliance/volume-alerts", () => {
    return HttpResponse.json({
      status: "ok",
      data: [
        {
          id: "alert_vol_1",
          type: "volume",
          address: "GDRISK7W7YQF4LQRYR6D2AH6FZKBX6E5D3EXAMPLEADDRESS",
          amount: 150000,
          asset_code: "USDC",
          threshold: 100000,
          severity: "critical",
          status: "open",
          reason: "Large transfer volume: 150,000 USDC exceeds threshold of 100,000",
          created_at: new Date().toISOString(),
        },
      ],
    });
  }),

  http.get("/api/compliance/risk-score/:address", ({ params }) => {
    const address = params.address as string;
    const isHighRisk = address.includes("RISK");
    return HttpResponse.json({
      status: "ok",
      data: {
        address,
        score: isHighRisk ? 85 : 15,
        level: isHighRisk ? "critical" : "low",
        factors: isHighRisk
          ? [
              {
                label: "Sanctions Association",
                impact: "negative",
                score: 90,
                description: "Direct interaction with flagged mixer smart contract.",
              },
            ]
          : [],
        last_evaluated_at: new Date().toISOString(),
      },
    });
  }),

  http.post("/api/compliance/risk-override", async ({ request }) => {
    const body = (await request.json()) as { address: string; score: number; level: string; justification: string };
    return HttpResponse.json({
      status: "ok",
      data: {
        id: "override_1",
        address: body.address,
        score: body.score,
        level: body.level,
        justification: body.justification,
        admin_id: "admin_123",
        created_at: new Date().toISOString(),
      },
    });
  }),

  http.get("/api/compliance/sanctions-check/:address", ({ params }) => {
    const address = params.address as string;
    const isHighRisk = address.includes("RISK");
    return HttpResponse.json({
      status: "ok",
      data: {
        address,
        is_flagged: isHighRisk,
        status: isHighRisk ? "flagged" : "clear",
        lists: isHighRisk ? ["OFAC SDN List", "EU Consolidated List"] : [],
        match_score: isHighRisk ? 95 : 0,
        checked_at: new Date().toISOString(),
        recommendation: isHighRisk
          ? "Reject transaction and freeze associated assets immediately."
          : "No action required.",
      },
    });
  }),
];

export const handlers = [
  ...plansHandlers,
  ...claimsHandlers,
  ...lendingHandlers,
  ...emergencyHandlers,
  ...messagesHandlers,
  ...willDocumentsHandlers,
  ...notificationsHandlers,
  ...aiOptimizationHandlers,
  ...complianceHandlers,
  ...anchorHandlers,
];

