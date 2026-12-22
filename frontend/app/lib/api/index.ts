/**
 * API Services Index
 * Central export point for all API services
 */

export { apiClient, ApiClient, ApiError } from "./client";
export type {
  ApiResponse,
  PaginatedResponse,
  RequestConfig,
  RetryConfig,
  SignatureAuth,
} from "./client";

import { AdminAPI } from "./admin";
export { AdminAPI } from "./admin";
export type {
  AdminMetrics,
  KycStatus,
  AuditLog,
  InsuranceFund,
  InsuranceFundDashboard,
} from "./admin";

import { PlansAPI } from "./plans";
export { PlansAPI } from "./plans";
export type {
  Plan,
  CreatePlanRequest,
  UpdatePlanRequest,
  ClaimPlanRequest,
  PlanStatistics,
  PlanStatisticsFilters,
  AssetLockedValue,
} from "./plans";

import { createLendingAPI } from "./lending";
export { createLendingAPI, LendingAPI } from "./lending";
export type {
  PoolState,
  UserLendingData,
  LendingTransaction,
} from "./lending";

import { ComplianceAPI } from "./compliance";
export { ComplianceAPI, createComplianceAPI } from "./compliance";
export type {
  AlertStatus,
  ComplianceAlert,
  ComplianceSeverity,
  RiskFactor,
  RiskLevel,
  RiskOverride,
  RiskOverrideRequest,
  RiskScore,
  SanctionsCheck,
} from "./compliance";

import { InheritanceAPI } from "./inheritance";
export { AnchorAPI, anchorAPI } from "./anchor";
export type { AnchorFeeQuote } from "./anchor";
export { InheritanceAPI } from "./inheritance";
export type {
  PlanBeneficiaryRequest,
  CreatePlanRequest as CreateInheritancePlanRequest,
  PingRequest,
  PayoutRequest,
  BeneficiaryResponse,
  PlanResponse,
  PingResponse,
  PayoutRow,
  PayoutStatusResponse,
  GetPlansQuery,
  GetPayoutsQuery,
} from "./inheritance";

import { businessAssetsAPI } from "./businessAssets";
export { BusinessAssetsAPI, businessAssetsAPI } from "./businessAssets";
export type {
  AssetSigner,
  AssetVerificationStatus,
  AssociatedPlan,
  BusinessAsset,
  BusinessAssetDocument,
  LedgerType,
} from "./businessAssets";

// Create instances
const adminAPI = new AdminAPI();
const plansAPI = new PlansAPI();
const complianceAPI = new ComplianceAPI();
const inheritanceAPI = new InheritanceAPI();

// Re-export commonly used services
export const api = {
  admin: adminAPI,
  plans: plansAPI,
  lending: createLendingAPI(),
  compliance: complianceAPI,
  inheritance: inheritanceAPI,
  businessAssets: businessAssetsAPI,
};

export default api;
