/**
 * Lending Pool API Client
 */
import { API_BASE_URL, walletHeaders, type WalletSigner } from "./walletRequest";

export interface PoolState {
  total_deposits: string;
  total_borrowed: string;
  utilization_rate: number;
  current_apy: number;
  reserve_factor: number;
}

export interface UserLendingData {
  shares: string;
  underlying_balance: string;
  total_earnings: string;
  deposit_history: LendingTransaction[];
}

export interface LendingTransaction {
  id: string;
  type: 'DEPOSIT' | 'WITHDRAW';
  amount: string;
  timestamp: string;
  tx_hash: string;
  status: 'PENDING' | 'COMPLETED' | 'FAILED';
}

/** Outcome of a deposit or withdrawal. Amounts are whole token units. */
export interface LendingOperation {
  tx_hash: string;
  amount: string;
  shares: string;
  /** `PENDING` was sent but is not confirmed yet; it settles in the history. */
  status: 'PENDING' | 'COMPLETED';
}

export class LendingAPI {
  private baseUrl: string;
  private getAuthToken: () => string | null;

  constructor(baseUrl: string = "", getAuthToken: () => string | null) {
    this.baseUrl = baseUrl;
    this.getAuthToken = getAuthToken;
  }

  private async request<T>(endpoint: string, options: RequestInit = {}): Promise<T> {
    const token = this.getAuthToken();
    const headers: Record<string, string> = {
      "Content-Type": "application/json",
      ...((options.headers as Record<string, string>) || {}),
    };

    if (token) {
      headers["Authorization"] = `Bearer ${token}`;
    }

    const response = await fetch(`${this.baseUrl}${endpoint}`, {
      ...options,
      headers,
    });

    if (!response.ok) {
      const error = await response.json().catch(() => ({}));
      throw new Error(error.error || `Request failed with status ${response.status}`);
    }

    return response.json();
  }

  async getPoolState(): Promise<PoolState> {
    return this.request<PoolState>("/api/lending/pool-state");
  }

  async getUserShares(address: string): Promise<UserLendingData> {
    return this.request<UserLendingData>(`/api/lending/shares/${address}`);
  }

  async getCurrentRate(): Promise<{ apy: number }> {
    return this.request<{ apy: number }>("/api/lending/current-rate");
  }

  /**
   * Relays a `deposit(depositor, asset, amount)` transaction signed by the
   * wallet. Repeating the same signed transaction is safe: the backend returns
   * the outcome it already recorded.
   */
  async deposit(
    amount: string,
    signedTransaction: string,
    signer?: WalletSigner,
  ): Promise<LendingOperation> {
    return this.write("deposit", { amount, signed_transaction: signedTransaction }, signer);
  }

  /** Relays a `withdraw(depositor, asset, shares)` transaction. See `deposit`. */
  async withdraw(
    shares: string,
    signedTransaction: string,
    signer?: WalletSigner,
  ): Promise<LendingOperation> {
    return this.write("withdraw", { shares, signed_transaction: signedTransaction }, signer);
  }

  /** Authenticates with a wallet signature, or the bearer token without a signer. */
  private async write(
    action: "deposit" | "withdraw",
    payload: object,
    signer?: WalletSigner,
  ): Promise<LendingOperation> {
    const body = JSON.stringify(payload);
    return this.request<LendingOperation>(`/api/lending/${action}`, {
      method: "POST",
      headers: signer ? await walletHeaders(signer, body) : undefined,
      body,
    });
  }
}

export function createLendingAPI(
  getAuthToken: () => string | null = () => localStorage.getItem("auth_token")
): LendingAPI {
  return new LendingAPI(API_BASE_URL, getAuthToken);
}

export default createLendingAPI;
