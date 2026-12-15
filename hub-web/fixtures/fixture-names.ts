// The fixture names every harness agrees on. Pure data, no imports, so a Node test can read it.
export const FIXTURE_NAMES = [
  "paired-machines", "paired-machines-down", "conversations-machine-down-long", "conversations-machine-label-overlong", "conversations-list", "conversations-lanes", "conversation", "conversation-replied", "conversation-error",
  "conversation-thread", "conversation-evidence", "conversation-terminal",
  "conversation-ask", "conversation-ask-answered", "conversation-blocker", "conversation-pairs",
  "conversation-code-frames", "conversation-task-links", "conversation-rich-content", "conversation-attachment", "conversation-sent-attachment", "conversation-attachment-failure", "conversation-empty", "conversation-empty-long-machine", "conversation-cassy-badge-long-machine", "conversation-composer", "conversation-keyboard", "conversation-upload-progress", "conversation-upload-refusal",
  "conversation-sessions", "conversation-earlier", "conversation-dated", "conversation-clock-ahead", "conversations-sessions",
  "conversations-session-ended",
  "conversations-session-end-error",
  "conversation-needs-pairing",
  "conversation-interrupt-unavailable",
  "conversation-raw-output",
  "supervisor-controls-model",
  "supervisor-controls-usage",
  "conversation-show-work",
  "conversation-worker-timeline",
  "conversation-visual-page",
  "attention-notice-details",
  "fleet-ops-menu",
  "fleet-ops-confirm",
  "fleet-ops-undo",
  "fleet-ops-write-access",
  "fleet-ops-write-access-confirm",
  "connection-failed-retry",
  "connection-fatal-browser",
  "pairing-step-1",
  "pairing-email",
  "pairing-code",
  "pairing-cleanup",
  "conversation-long-status",
  "conversation-loading-earlier",
  "conversation-opening",
  "conversation-mic-idle",
  "conversation-mic-listening",
  "conversation-mic-unavailable",
  "conversation-draft-too-long",
  "conversation-draft-not-saved",
  "conversation-unconfirmed-dismissed",
  "conversations-loading",
  "conversations-unpaired",
  "launch-open",
  "launch-ready",
  "launch-accounts-loading",
  "launch-signed-out",
  "launch-gateway-down",
  "launch-refused-account",
  "launch-refused-machine",
  "launch-starting",
  "accounts",
  "accounts-read-only",
  "accounts-gateway",
  "accounts-gateway-unreachable",
  "appearance",
  "appearance-agent-theme",
  "theme-specimen",
] as const;

export type FixtureName = (typeof FIXTURE_NAMES)[number];

/**
 * Components the visual-QA gate has no fixture for (it keeps its own copy of
 * FIXTURE_NAMES), shown by the themeability probe so no component goes unchecked.
 */
export const COMPONENT_VIEWS = ["command-palette", "toast", "toast-failure", "emoji-picker", "image-viewer", "quality-sheet", "team-tab", "release-firework", "accounts-menu"] as const;

export type ComponentView = (typeof COMPONENT_VIEWS)[number];
export type ViewName = FixtureName | ComponentView;
export const VIEW_NAMES: readonly ViewName[] = [...FIXTURE_NAMES, ...COMPONENT_VIEWS];
