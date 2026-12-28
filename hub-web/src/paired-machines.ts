import { cloudBrand, escapeHtml } from './cloud-brand';
import { machineVersionMarkup } from './machine-version';
import { BROWSER_BLOCKED, BROWSER_UNSUPPORTED, CANT_REACH_RETRYING, NEEDS_PAIRING, UNREACHABLE, UNSTEADY, machineConnectionLabel, type MachineConnectionLabelState } from './connection-state';
import type { FleetControlGate } from './fleet-permissions';
import { commandTokensMarkup } from './command-tokens';
import { FACTORY_MANAGE_CAPABILITY, FACTORY_OPERATE_CAPABILITY } from './pairing-scopes';
export { CANT_REACH_RETRYING } from './connection-state';

export interface PairedMachineRow {
  cause?: string;
  id: string;
  label: string;
  address: string;
  connection: string;
  connected: boolean;
  everConnected?: boolean;
  connectionState?: MachineConnectionLabelState;
  lastSeen: string;
  runtime?: string;
  installed?: string;
  latestRelease?: string;
  fleet?: { readonly operate: FleetControlGate; readonly manage: FleetControlGate };
}

export interface PairedMachineActions {
  readonly installations?: (id: string) => void;
  readonly allowManagingWorkers?: (id: string) => Promise<void>;
  readonly copy?: (text: string) => Promise<void> | void;
  readonly restartHub?: (id: string) => Promise<void>;
}

function fleetPermissionMarkup(id: string, kind: 'operate' | 'manage', name: string, gate: FleetControlGate, label: string): string {
  const key = `${kind}-${id.replace(/[^a-z0-9_-]/gi, '_')}`;
  const state = gate.allowed ? 'Allowed' : gate.state;
  const also = kind === 'manage' ? '<p class="field-hint fleet-permission-also">Also needed to grant a task write access outside its worktree.</p>' : '';
  const head = `<p class="fleet-permission-head"><span class="fleet-permission-name" data-testid="fleet-permission-name">${escapeHtml(name)}</span> <span class="fleet-permission-state" id="fleet-state-${key}" data-testid="fleet-permission-state">${escapeHtml(state)}</span></p>`;
  if (gate.allowed) return `<div class="fleet-permission" data-testid="fleet-permission" data-permission="${kind}" data-allowed="true">${head}${also}</div>`;
  const reason = `<p class="field-hint fleet-permission-reason" id="fleet-reason-${key}">${escapeHtml(gate.reason)}</p>`;
  const grant = gate.grantable
    ? `<div class="fleet-permission-grant"><button type="button" class="fleet-permission-allow" data-fleet-allow="${escapeHtml(id)}" aria-describedby="fleet-reason-${key}">Allow managing workers</button></div>`
    : `<p class="field-hint fleet-permission-invite" id="fleet-invite-${key}">Run this on ${escapeHtml(label)} and open the link it prints in this browser:</p><div class="pair-code-actions fleet-permission-command"><code>${commandTokensMarkup(gate.command)}</code><button type="button" class="fleet-permission-copy" data-command="${escapeHtml(gate.command)}" aria-describedby="fleet-invite-${key}">Copy command</button></div>`;
  return `<div class="fleet-permission" data-testid="fleet-permission" data-permission="${kind}" data-allowed="false">${head}${reason}${also}${grant}</div>`;
}

export function fleetPermissionsMarkup(row: Pick<PairedMachineRow, 'id' | 'label' | 'fleet'>): string {
  if (!row.fleet) return '';
  return `<h4 class="fleet-permissions-title">Fleet permissions</h4>${fleetPermissionMarkup(row.id, 'operate', FACTORY_OPERATE_CAPABILITY, row.fleet.operate, row.label)}${fleetPermissionMarkup(row.id, 'manage', FACTORY_MANAGE_CAPABILITY, row.fleet.manage, row.label)}`;
}

export function machineFooterMarkup(rows: readonly PairedMachineRow[], sessions: number | undefined, build: string, loading = false, lastKnown: boolean | number = false): string {
  const connected = rows.filter(row => row.connected).length;
  const machine = loading ? 'Paired machines' : rows.length === 1 ? rows[0].label : `${rows.length} paired machines`;
  const labels = rows.map(row => row.connectionState
    ? machineConnectionLabel(row.connectionState, row.everConnected ?? false)
    : row.connection);
  const retryable = rows.filter((_row, index) => labels[index] !== NEEDS_PAIRING && labels[index] !== UNREACHABLE && labels[index] !== BROWSER_UNSUPPORTED);
  const blocked = retryable.length > 0 && retryable.every(row => labels[rows.indexOf(row)] === BROWSER_BLOCKED);
  const unreachable = retryable.length > 0 && retryable.every(row => row.connection === CANT_REACH_RETRYING);
  const unsteady = retryable.length > 0 && labels.every(label => label === UNSTEADY || label === NEEDS_PAIRING);
  const down = rows.filter(row => !row.connected);
  const partial = down.length === 1 ? `${outageWords(down[0]!.connection)} ${shortMachineName(down[0]!.label)}` : `${down.length} not connected`;
  const state = loading ? 'Loading…' : connected ? (connected === rows.length ? 'Connected' : partial)
    : !rows.length ? 'Not paired'
    : !retryable.length ? labels[0]
    : unsteady ? UNSTEADY
    : blocked ? BROWSER_BLOCKED
    : retryable.some(row => row.everConnected) ? 'Reconnecting'
    : unreachable ? CANT_REACH_RETRYING : 'Connecting…';
  const dot = connected && connected === rows.length ? ' connected' : connected || state === UNSTEADY ? ' partial' : '';
  return `<button id="paired-machines-toggle" type="button" aria-haspopup="dialog"><span class="pairing-dot${dot}" data-testid="pairing-dot" aria-hidden="true"></span><span title="${escapeHtml(machine)}">${escapeHtml(machine)}</span><span data-reconnecting="${state === 'Reconnecting'}" data-testid="machine-badge-state" class="machine-badge-state${/\s/.test(state.trim()) ? '' : ' whole'}" title="${escapeHtml(state)}">${escapeHtml(state)}</span></button><div class="hub-footer-meta" data-testid="hub-footer-meta"><span data-testid="hub-footer-sessions">${sessions === undefined ? 'Conversations not loaded yet' : `${sessions} ${sessions === 1 ? 'conversation' : 'conversations'}${lastKnownSuffix(sessions, lastKnown)}`}</span><span title="Web client release and build">Web ${escapeHtml(build)}</span></div>`;
}

function lastKnownSuffix(sessions: number, lastKnown: boolean | number): string {
  if (lastKnown === true || (typeof lastKnown === 'number' && lastKnown >= sessions && lastKnown > 0)) return ', last known';
  return typeof lastKnown === 'number' && lastKnown > 0 ? ` · ${lastKnown} last known` : '';
}

function shortMachineName(label: string): string {
  return label.split(' · ')[0]?.trim() || label.trim();
}

function outageWords(connection: string): string {
  if (connection === CANT_REACH_RETRYING || connection === UNREACHABLE) return "Can't reach";
  if (connection === BROWSER_BLOCKED) return 'Browser is blocking';
  if (connection === BROWSER_UNSUPPORTED) return "Browser can't connect to";
  if (connection === NEEDS_PAIRING) return 'Needs pairing:';
  if (connection === UNSTEADY) return 'Unsteady:';
  if (connection === 'Reconnecting') return 'Reconnecting to';
  if (connection.startsWith('Connecting') || connection === 'Idle') return 'Connecting to';
  return `${connection}:`;
}

export function orderPairedMachines<T extends Pick<PairedMachineRow, 'connected'>>(rows: readonly T[]): T[] {
  return [...rows.filter(row => !row.connected), ...rows.filter(row => row.connected)];
}

export function pairedMachinesDialogMarkup(): string {
  return `<dialog id="paired-machines-dialog" aria-labelledby="paired-machines-title"><header class="machines-dialog-heading">${cloudBrand()}<button id="paired-machines-close" type="button" aria-label="Close paired machines">×</button></header><h2 id="paired-machines-title">Paired machines</h2><p class="machine-register-hint" data-testid="machine-register-hint">Paired with this browser. Removing a machine here leaves its other devices connected.</p><div id="paired-machines-list"></div><p id="paired-machines-error" role="alert" hidden></p><button id="paired-machines-add" type="button">Pair a machine</button></dialog>`;
}

export function renderPairedMachines(container: HTMLElement, rows: readonly PairedMachineRow[], remove: (id: string) => Promise<void>, options: { reorder?: boolean } & PairedMachineActions = {}): void {
  const ids = new Set(rows.map(row => row.id));
  for (const node of container.querySelectorAll<HTMLElement>('[data-machine-id]')) if (!ids.has(node.dataset.machineId!)) node.remove();
  let empty = container.querySelector<HTMLElement>('.machine-register-empty');
  if (!rows.length && !empty) { empty = document.createElement('p'); empty.className = 'machine-register-empty'; empty.textContent = 'No machines paired with this browser.'; container.append(empty); }
  if (rows.length) empty?.remove();
  for (const row of rows) {
    let node = Array.from(container.children).find(node => (node as HTMLElement).dataset.machineId === row.id) as HTMLElement | undefined;
    if (!node) {
      node = document.createElement('section'); node.className = 'paired-machine'; node.dataset.machineId = row.id; node.dataset.testid = 'paired-machine';
      node.innerHTML = '<h3></h3><p class="paired-machine-address"></p><p class="paired-machine-state" data-testid="paired-machine-state"></p><p class="paired-machine-seen" data-testid="paired-machine-seen"></p><p class="paired-machine-runtime" data-testid="paired-machine-runtime"></p><section class="paired-machine-fleet" hidden></section><button type="button" class="paired-machine-remove">Remove from this browser</button>';
      const button = node.querySelector<HTMLButtonElement>('.paired-machine-remove')!;
      button.onclick = async () => {
        if (button.dataset.confirm !== 'true') { button.dataset.confirm = 'true'; button.textContent = 'Confirm removal'; return; }
        button.disabled = true;
        try { await remove(row.id); } finally { button.disabled = false; delete button.dataset.confirm; button.textContent = 'Remove from this browser'; }
      };
      button.onblur = () => { delete button.dataset.confirm; button.textContent = 'Remove from this browser'; };
      container.append(node);
    }
    const texts = { h3: row.label, '.paired-machine-address': row.address, '.paired-machine-state': row.cause ?? row.connection, '.paired-machine-seen': row.lastSeen };
    for (const [selector, text] of Object.entries(texts)) { const target = node.querySelector(selector)!; if (target.textContent !== text) target.textContent = text; }
    const runtime = node.querySelector('.paired-machine-runtime')!;
    const paintVersion = () => {
      const pressed = node.dataset.restartPress === 'restarting' || node.dataset.restartPress === 'failed' ? node.dataset.restartPress : 'idle';
      const versionMarkup = machineVersionMarkup(row.runtime, row.latestRelease, row.connected ? 'Version unknown' : 'Version unknown until it connects', row.installed,
        options.restartHub && row.connected && row.fleet?.manage.allowed ? pressed : undefined);
      if (runtime.innerHTML !== versionMarkup) runtime.innerHTML = versionMarkup;
      const restart = runtime.querySelector<HTMLButtonElement>('[data-hub-restart]');
      if (!restart) delete node.dataset.restartPress;
      else restart.onclick = () => {
        node.dataset.restartPress = 'restarting'; paintVersion();
        void options.restartHub!(row.id).catch(() => { node.dataset.restartPress = 'failed'; paintVersion(); });
      };
    };
    paintVersion();
    renderFleetPermissions(node, row, options);
    if (options.installations) {
      let inventory = node.querySelector<HTMLButtonElement>('.paired-machine-installations');
      if (!inventory) {
        inventory = document.createElement('button'); inventory.type = 'button';
        inventory.className = 'paired-machine-installations';
        node.insertBefore(inventory, node.querySelector('.paired-machine-remove'));
      }
      inventory.textContent = `Browser installations on ${row.label}`;
      inventory.onclick = () => options.installations?.(row.id);
    }
  }
  if (options.reorder === false) return;
  const current = [...container.querySelectorAll<HTMLElement>('[data-machine-id]')];
  const nodes = rows.map(row => current.find(node => node.dataset.machineId === row.id)).filter((node): node is HTMLElement => Boolean(node));
  if (nodes.every((node, index) => current[index] === node)) return;
  const anchor = container.querySelector('.machine-register-empty');
  for (const node of nodes) container.insertBefore(node, anchor);
}

function renderFleetPermissions(node: HTMLElement, row: PairedMachineRow, actions: PairedMachineActions): void {
  const block = node.querySelector<HTMLElement>('.paired-machine-fleet');
  if (!block) return;
  const markup = fleetPermissionsMarkup(row);
  block.hidden = markup === '';
  if (block.dataset.markup === markup) return;
  block.dataset.markup = markup;
  block.setAttribute('aria-label', `Fleet permissions on ${row.label}`);
  block.innerHTML = markup;
  for (const copy of block.querySelectorAll<HTMLButtonElement>('.fleet-permission-copy')) {
    copy.onclick = () => { void actions.copy?.(copy.dataset.command ?? ''); copy.textContent = 'Copied'; };
  }
  const allow = block.querySelector<HTMLButtonElement>('.fleet-permission-allow');
  if (allow) {
    allow.onclick = async () => {
      if (allow.dataset.confirm !== 'true') { allow.dataset.confirm = 'true'; allow.textContent = `Confirm: allow managing workers on ${row.label}`; return; }
      allow.disabled = true;
      try { await actions.allowManagingWorkers?.(row.id); } finally { allow.disabled = false; delete allow.dataset.confirm; allow.textContent = 'Allow managing workers'; }
    };
    allow.onblur = () => { delete allow.dataset.confirm; allow.textContent = 'Allow managing workers'; };
  }
}
