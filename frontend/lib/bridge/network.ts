/**
 * Chain-specific testnet block explorer configuration.
 * Used to render clickable transaction links in BridgeProgressStepper.
 */

export type ChainId = "ETH" | "BSC" | "POL" | "SOL" | "AVA" | "ARB" | "OPT" | "stellar";

interface ExplorerConfig {
  label: string;
  baseUrl: string;
  txPath: (txHash: string) => string;
}

const EXPLORERS: Record<ChainId, ExplorerConfig> = {
  ETH: {
    label: "Sepolia",
    baseUrl: "https://sepolia.etherscan.io",
    txPath: (tx) => `/tx/${tx}`,
  },
  BSC: {
    label: "BSC Testnet",
    baseUrl: "https://testnet.bscscan.com",
    txPath: (tx) => `/tx/${tx}`,
  },
  POL: {
    label: "Amoy",
    baseUrl: "https://amoy.polygonscan.com",
    txPath: (tx) => `/tx/${tx}`,
  },
  ARB: {
    label: "Arbitrum Sepolia",
    baseUrl: "https://sepolia.arbiscan.io",
    txPath: (tx) => `/tx/${tx}`,
  },
  OPT: {
    label: "Optimism Sepolia",
    baseUrl: "https://sepolia.optimism.io",
    txPath: (tx) => `/tx/${tx}`,
  },
  AVA: {
    label: "Avalanche Fuji",
    baseUrl: "https://testnet.snowtrace.io",
    txPath: (tx) => `/tx/${tx}`,
  },
  SOL: {
    label: "Solana Devnet",
    baseUrl: "https://explorer.solana.com",
    txPath: (tx) => `/tx/${tx}?cluster=devnet`,
  },
  stellar: {
    label: "Stellar Testnet",
    baseUrl: "https://stellar.expert/explorer/testnet",
    txPath: (tx) => `/tx/${tx}`,
  },
};

export function getExplorer(chainId: ChainId): ExplorerConfig | undefined {
  return EXPLORERS[chainId];
}

export function buildExplorerUrl(chainId: ChainId, txHash: string): string | undefined {
  const explorer = getExplorer(chainId);
  if (!explorer) return undefined;
  return `${explorer.baseUrl}${explorer.txPath(txHash)}`;
}
