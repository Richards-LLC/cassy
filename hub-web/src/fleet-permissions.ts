import {
  FACTORY_MANAGE_CAPABILITY,
  FACTORY_MANAGE_SCOPE,
  FACTORY_OPERATE_CAPABILITY,
  FACTORY_OPERATE_SCOPE,
  canEnableFactoryOperate,
  scopeGrantCommand,
  scopeLabel,
} from "./pairing-scopes";
import type { Scope } from "./types";

export type FleetOperation =
  | "ask-merge"
  | "focus-epic"
  | "add-workers"
  | "pause-worker"
  | "assign-task"
  | "restart-worker"
  | "stop-worker"
  | "end-session"
  | "write-access"
  | "bestow-crown"
  | "restart-hub";


const OPERATION_SCOPE: Readonly<Record<FleetOperation, Scope>> = {
  "ask-merge": "message-send",
  "focus-epic": FACTORY_OPERATE_SCOPE,
  "add-workers": FACTORY_OPERATE_SCOPE,
  "pause-worker": FACTORY_OPERATE_SCOPE,
  "assign-task": FACTORY_OPERATE_SCOPE,
  "restart-worker": FACTORY_MANAGE_SCOPE,
  "stop-worker": FACTORY_MANAGE_SCOPE,
  "end-session": FACTORY_MANAGE_SCOPE,
  "write-access": FACTORY_MANAGE_SCOPE,
  "bestow-crown": FACTORY_MANAGE_SCOPE,
  "restart-hub": FACTORY_MANAGE_SCOPE,
};

export function fleetOperationScope(operation: FleetOperation): Scope {
  return OPERATION_SCOPE[operation];
}

export const NOT_ALLOWED_ON_PAIRING = "Not allowed on this pairing";

export type FleetControlGate =
  | { readonly allowed: true; readonly scope: Scope }
  | {
    readonly allowed: false;
    readonly scope: Scope;
    readonly state: string;
    readonly reason: string;
    readonly grantable: boolean;
    readonly command: string;
  };

const PERMISSION_NAME: Partial<Record<Scope, string>> = {
  [FACTORY_OPERATE_SCOPE]: FACTORY_OPERATE_CAPABILITY,
  [FACTORY_MANAGE_SCOPE]: FACTORY_MANAGE_CAPABILITY,
  "message-send": "Send messages to supervisors",
};

export function fleetControlGate(scopes: readonly Scope[], operation: FleetOperation, controllerOrigin: string): FleetControlGate {
  const scope = fleetOperationScope(operation);
  if (scopes.includes(scope)) return { allowed: true, scope };
  const grantable = scope === FACTORY_OPERATE_SCOPE && canEnableFactoryOperate(scopes);
  return {
    allowed: false,
    scope,
    state: NOT_ALLOWED_ON_PAIRING,
    reason: `Needs the ${PERMISSION_NAME[scope] ?? scopeLabel(scope)} permission.`,
    grantable,
    command: scopeGrantCommand(controllerOrigin, scopes, scope),
  };
}
