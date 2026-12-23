"use client";

import type { ReactNode } from "react";
import { AlertCircle, type LucideIcon, Wallet } from "lucide-react";
import { useWallet } from "@/context/WalletContext";

export const primaryButton =
  "inline-flex items-center justify-center gap-2 rounded-xl bg-[#33C5E0] px-4 py-2.5 text-sm font-semibold text-slate-950 hover:bg-[#55d5eb] disabled:opacity-50";
export const secondaryButton =
  "inline-flex items-center justify-center gap-2 rounded-xl border border-white/10 px-4 py-2.5 text-sm font-medium text-slate-200 hover:bg-white/5 disabled:opacity-50";

export function LoadingState({ label, rows = 3 }: { label: string; rows?: number }) {
  return (
    <div role="status" className="space-y-3">
      <span className="sr-only">{label}</span>
      {Array.from({ length: rows }, (_, index) => (
        <div key={index} className="h-20 animate-pulse rounded-2xl bg-white/5" />
      ))}
    </div>
  );
}

export function ErrorState({ message, onRetry }: { message: string; onRetry?: () => void }) {
  return (
    <div
      role="alert"
      className="flex flex-wrap items-center gap-3 rounded-2xl border border-red-500/20 bg-red-500/5 p-4 text-sm text-red-200"
    >
      <AlertCircle size={16} aria-hidden="true" className="shrink-0" />
      <p className="min-w-0 flex-1">{message}</p>
      {onRetry && (
        <button type="button" onClick={onRetry} className={secondaryButton}>
          Try again
        </button>
      )}
    </div>
  );
}

interface EmptyStateProps {
  icon: LucideIcon;
  title: string;
  description: string;
  children?: ReactNode;
}

export function EmptyState({ icon: Icon, title, description, children }: EmptyStateProps) {
  return (
    <div className="flex flex-col items-center gap-3 rounded-2xl border border-dashed border-white/15 px-6 py-10 text-center">
      <span className="flex h-12 w-12 items-center justify-center rounded-2xl bg-white/5 text-slate-400">
        <Icon size={20} aria-hidden="true" />
      </span>
      <p className="text-sm font-semibold text-white">{title}</p>
      <p className="max-w-md text-sm text-slate-400">{description}</p>
      {children && <div className="mt-1 flex flex-wrap justify-center gap-3">{children}</div>}
    </div>
  );
}

export function ConnectWalletState({ description }: { description: string }) {
  const { openModal } = useWallet();
  return (
    <EmptyState icon={Wallet} title="Connect your wallet" description={description}>
      <button type="button" onClick={openModal} className={primaryButton}>
        Connect wallet
      </button>
    </EmptyState>
  );
}
