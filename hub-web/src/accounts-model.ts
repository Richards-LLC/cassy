export interface AccountWindow { name: string; used_percent: number | null; resets_at: string | null }
export type AccountOperation = "remove" | "disable" | "enable" | "rename" | "set_default";
export interface AccountRow {
  key: string; provider: "claude" | "codex" | "grok" | "antigravity"; name: string; display_name: string;
  location?: string;
  login_state: "logged_in" | "logged_out" | "never_logged_in" | "stale_login" | "unknown";
  disabled: boolean; duplicate_of: string | null; is_default: boolean; recommendation: string | null;
  exclusion?: string | null;
  windows: AccountWindow[]; usage_observed_at: string | null;
  usage_source?: UsageSource;
  reason?: string | null;
  capabilities: Record<AccountOperation, string | null>;
}
export type UsageSource = "hub" | "not_on_hub" | "hub_unreachable";
export interface QuotaSource { state: "off" | "hub" | "unreachable"; reason?: string;  last_read_at?: string }
export interface AccountsCatalog { accounts: AccountRow[]; quota_source?: QuotaSource; gateway_enabled?: boolean }
export interface HubAccount {
  provider: string; label: string; state: "active" | "disabled" | "unavailable";
  recent_requests: number; recent_failed: number; recent_minutes?: number;
  plan?: string | null; windows?: AccountWindow[]; usage_observed_at?: string | null;
  usage_source?: string | null; reason?: string | null;
}
export interface GatewayInventory {
  status: "off" | "ready" | "unavailable"; enabled?: boolean; reason?: string; host?: "loopback" | "tailnet";
  inventory: "ok" | "off" | "unavailable"; inventory_reason?: string;
  accounts: HubAccount[]; team_accounts: number; last_read_at?: string;
}
export interface AccountChange { operation: AccountOperation; account: string; confirmation?: string; new_name?: string }

export function accountTime(instant: string): string {
  const date = new Date(instant);
  if (!Number.isFinite(date.getTime())) return "unknown time";
  return new Intl.DateTimeFormat("en-US", { timeZone: "America/New_York", month: "short", day: "numeric", hour: "numeric", minute: "2-digit", hour12: true, timeZoneName: "shortGeneric" }).format(date);
}

