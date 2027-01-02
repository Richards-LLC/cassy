import { bindEmojiComposer } from "./emoji-composer";
import { bindComposerHistory } from "./composer-history";
import { StatusRefresh } from "./status-refresh";
import { canReloadNow, confirmText, SlashCommands, SupervisorCommandSession } from "./supervisor-commands";
import { usagePillText, type ControlView } from "./supervisor-control-model";
import type { ControlsPanel } from "./supervisor-controls";
import { avatarLetters, modelLabel, providerAvatarMarkup } from "./provider-mark";
import { sessionEndSummary, syncEndedComposer, syncModelControls } from "./conversation-shell";
import { closeAppSwitcherAfterFollow, explorerOrigin, explorerUrl } from "./app-switcher";
import { InstallationAccess, watchInstallations } from "./installation-access";
import { installationStore } from "./storage";

import { statusClass, statusLabel, workerProgress, workerState, releaseProgress, taskGroups, type ReleaseEpic, type ProgressTask } from "./progress-model";
import { releaseHeader, workerTaskLine } from "./progress-view";
import { deliveryPreview, displayCounts, projectEpics, projectStatusLine, operatorActions, releaseSnapshots, type ReconciledReleaseScope, type EpicSessionProgress } from "./progress-model";
import { liveEpicsSection, projectSessions } from "./epic-progress";
import { presentFleetSheet } from "./fleet-sheet";
import { menuButton, menuList, watchMenu } from "./menu";
import { CAUSE_COPY } from "./connection-diagnostics";
import { withRequestDeadline } from "./request-deadline";
import { escapeHtml, projectTitle } from "./cloud-brand";
import { cassyLoaded, cassyLoadedBadge, LatestRelease, RELEASE_CHECK_INTERVAL, supervisorBuildNotice, supervisorBuildWarning } from "./machine-version";
import { ReleaseFirework } from "./release-firework";
import { FireworkPicker } from "./firework-picker";
import { VIEWER_UPDATED } from "./viewer-chunk";
import { everyDraftKept, watchHubBuild } from "./hub-build-reload";
import { setHtml, trustedHtml } from "./html";
import { CANT_REACH_RETRYING, machineFooterMarkup, orderPairedMachines, pairedMachinesDialogMarkup, renderPairedMachines, type PairedMachineRow } from "./paired-machines";
import { pendingSessionLabel, reconcileCatalog, sessionReachable, sessionRunning, sessionStopped, visibleCatalog } from "./worker-visibility";
import "./styles.css";
import { activityTime, filterConversationRows, groupConversationRows, machineActivityAt, machineName, plainActivity, type ConversationRow } from "./conversation-list";
import { ProjectNavigation, sessionProjectKey } from "./project-navigation";
import { installedVersion } from "./project-lanes";
import { projectCrown, updateCrownCountdowns } from "./project-crown";
import { commandPaletteMarkup, paletteEnterTarget, sessionJumpCommandMarkup } from "./palette-commands";
import { HistoryPageState, ConversationHistory, supervisorWorking, waitingQuestion } from "./conversation-history";
import { gridPlaceholder, threadBeforePanes } from "./early-thread";
import { arrivalStore, catalogCacheStore, validCachedSession, readMarkStore, draftStore, pendingSendStore, purgeConversations, type Arrivals, type Draft, type PendingSend } from "./conversation-store";
import { drainHeld, HeldSendFlushes } from "./held-send-flush";
import { CommanderJournal, REPLY_WRITE_BATCH, credentialFence, deliveryScope as makeDeliveryScope, scopeKey, type CredentialFence, type DeliveryScope, type JournalWrite } from "./commander-journal";
import { loadDismissedAsks, saveDismissedAsks, type DismissedAsksStorage } from "./dismissed-asks";
import { ConversationView, emptyActivityText, registerReplyImageResolver, type TurnRenderContext } from "./conversation-view";
import type { ArtifactViewResult } from "./artifact-open";
import { createSheetHost, findByFocusKey, focusKey, modalAbove, returnRail, seatedRail, seatRail, sheetHost } from "./attention-sheet";
import { NoticePersistence, isOperatorNotice, NOTICE_KIND, noticeFingerprint, noticeTime, planNotice } from "./operator-notices";
import { REFUSED_SEE_ABOVE, refusalSentence, refusal } from "./refusal";
import { installAttentionObjects } from "./attention-objects";
import { clearTransientAttachmentNotes, installAttachmentSheet, isVisualPage, restateAttachmentNotes, setAttachmentNote } from "./attachment-sheet";
import { inlineAttachment, retryAttachmentPreviews, stageItems } from "./rich-attachment";
import { retryReplyMedia } from "./reply-images";
import { sentAttachments } from "./sent-attachments";
import { artifactFailureFollowsConnection, artifactFailureIsAboutTheFile, artifactIdFromHref, artifactIsLocalOnly, artifactLinkFor, artifactOpenFailure, downloadArtifact, downloadFailure, openArtifact, type ArtifactMachineReach } from "./artifact-open";
import { focusConversationAction, applyActionAvailability, arrangeConversationShell, redrawAround, type ConversationShellModel, contextSheetWhere, ensureConversationStage, rawOutputDrawerMarkup, type ConversationRegions, bindKeyboardViewport, conversationAttentionBadge, loadedBadgeContent, keyboardViewportHeight, conversationListState, conversationNoMatchText, conversationSearchPlaceholder, conversationSkeletonMarkup, KEYBOARD_HINT_MEDIA_QUERY, fitConversationHost, applePlatform } from "./conversation-shell";
import { clockLabel } from "./thread-model";
import { syncContextRail, waitingOnOperator } from "./context-rail";
import { applyScheme, colourwayPreference, COLOURWAYS, markAppearanceCommands, schemePreference, setScheme, type Colourway, type SchemePreference } from "./scheme";
import { ThemeController } from "./theme";
import { paintThemeChip } from "./theme-chip";
import { enterTankMode, initTankMode, setTankWaiting, tankKeydown } from "./tank-mode";
import { applyAttentionEnrichment, attentionUrl, coalesceAttention, createAttentionItem, dismissableInfoItems, groupAttention, machineEventAttention, machineEventRaisesAttention, mergeAttentionItem, type AttentionAction, type AttentionContent, type AttentionEnrichment } from "./attention";
import { renderAttentionPanel } from "./attention-view";
import { AuthenticationError, HubConnectionSupervisor, HubRequestError, type ConnectionState, type HubMachineInfo } from "./connection";
import { BROWSER_BLOCKED, BROWSER_UNSUPPORTED, machineConnectionLabel, UNSTEADY, UNSTEADY_SENTENCE, type AttachSnapshot } from "./connection-state";
import { CONVERSATION_OPENING, OPENING_MOTION_DELAY_MS, attachInProgress, showOpeningInto, disconnectedView, fatalConnectionRecovery, lostConnectionBanner, outageControlsReason, outageRefusal, pairingControlsReason, pairingLostBanner, pairingRefusal, unsteadyBanner, renderConnectionSurfaceInto, sessionOutageControlsReason, sessionReconnectingBanner, shouldRetainDisconnectedFrame, transportFailureNeedsAttention } from "./connection-state-view";
import { ensureMachineConnection, replaceMachineConnection } from "./connection-lifecycle";
import { createDeviceKey } from "./dpop";
import { readPairingFragment, watchPairingFragment } from "./fragment";
import { createPairingDraft, updatePairingDraft, type PairingStep } from "./pairing-draft";
import { bindPairingDialogCancel, focusPairingFeedback } from "./pairing-dialog";
import { bindModal, closeModal, dismissModal, openModal } from "./modal";
import { EXPIRED_PAIRING_INVITATION_MESSAGE, INVALID_PAIRING_LINK_MESSAGE, cancellationOutcome, pairingCleanupFailureUpdate, pairingStorageClearFailureMessage, type CleanupStepContext } from "./pairing-cleanup";
import { PairingCleanupError, PairingExchangeError, PairingStorageError } from "./pairing-exchange-errors";
import { PairingOperationCoordinator, commitPairingResult } from "./pairing-operation";
import { LATE_ROLLBACK_FAILURE_MESSAGE, PairingCancellationTracker, cleanupRetryOutcome } from "./pairing-cancellation";
import { launchDropped, launchDroppedNotice, preselectedScopes, repairCommand, repairStatus } from "./pairing-scopes";
import { loadLaunchDropped, saveLaunchDropped } from "./launch-dropped";
import { canLaunch } from "./session-launch-access";
import type { LaunchSheet } from "./launch-session";
import { pendingPairingStoreFor, type PendingPairing, type PendingRelayRequest } from "./pending-pairing";
import { sendPairingCode } from "./pair-share";
import { DEFAULT_PAIRING_SCOPES, PairingRelayError, acknowledgePairing, createPairingRequest, pairingRelayOrigin, pollPairingRequest } from "./pairing-relay";
import { browserSupport, unsupportedBrowserNotice } from "./browser-support";
import { attentionStore, catalog } from "./storage";
import { OutputBytesSource, RAW_OUTPUT_NOTICE, ScrollbackTail, appendOutputTail, type ScrollbackPage } from "./raw-output";
import { firstAttachRetry, machineConnection, sessionConnection } from "./session-connection";
import { toastPlacementInThread, toastTopAboveAction, toastTopClearOfBanner } from "./toast-placement";
import { relativeTimestamp } from "./time";
import { fleetControlGate } from "./fleet-permissions";
import { FleetOpsState, UNDO_WINDOW_MS, newOperationId, requestMergeAction as requestMergeActionFor, type FleetAction, type FleetAgent, type FleetTask } from "./fleet-ops";
import { phoneFleetNotice, agentControls, headerControls, taskControls, undoBar, resultBar, type FleetHeaderPanel, type FleetOpsViewContext } from "./fleet-ops-view";
import { WriteGrantState, focusAfterResult, sendWriteGrant } from "./write-grant";
import { OPERATOR_PAIRING_CAPABILITY, pairingExpired, requestOperatorPairing, type PairingCard } from "./operator-pairing";
import { openPairingDialog } from "./operator-pairing-view";
import { announce, announceTo, openModalDialog, type AnnounceOptions } from "./live-region";
import { runFleetOperation } from "./fleet-ops-request";
import { detectSpeechInput, focusAfterDictation, SpeechDictationController, type SpeechInputCapability, type SpeechInputState } from "./speech-input";
import { clearStoredSelection, forgetMachine, loadStoredSelection, pairedSessionToOpen, restorableSession, saveStoredSelection, selectionAfterPairing, selectSelection, type SelectionState, type SelectionStorage, type SessionSelection } from "./session-selection";
import { planSupervisorSend, sendBlockTone, sendsOnEnter, SubmittingDrafts, supervisorMessage, supervisorTarget } from "./supervisor-message";
import { fieldMarkup } from "./field";
import { bindForm, fieldFeedback, isComposingKey } from "./form-submit";
import { readablePanes } from "./worker-visibility";
import { dormantCommandLabel, dormantRevealed, dormantRoute, saveDormantRevealed } from "./dormant-visibility";
import { PHONE_MEDIA_QUERY } from "./viewport";
import { TranscriptView } from "./transcript-view";
import { applyLiveRegions, type LiveRegionView } from "./live-regions";
import { DeferredRenderScheduler } from "./deferred-render";
import { FirstConnectionAnnouncer, installPairedMachine } from "./first-connection";
import { isEditableElement, renderDecision, shellSignature, type ShellSignatureParts } from "./render-model";
import { applyDraftNote, applyMicState, composerMarkup } from "./composer-markup";
import { countdownLabel, nextCountdown } from "./pairing-countdown";
import { browserLabel } from "./browser-label";
import type { OperatorInboxController } from "./inbox/controller";
import type { InboxView } from "./inbox/inbox-view";
import { inboxThreads } from "./inbox/projection";
import { IndexedDbInboxStore } from "./inbox/store";
import { bindRichInspectionUsage, countAttentionDelivery, countUsage, usage, type UsageAction } from "./usage";
import { WorkPicture } from "./work-picture";
import { livePhase } from "./live-phase";
import { bindTablist, markSelectedTab } from "./tabs";
import { renderWorkerTimeline, workerTimelineDialog, workerTimelineButton } from "./worker-timeline";
import type { ArtifactRef, AttentionItem, ConversationHistoryPage, HubSession, LeaseState, OperatorReply, ProjectCrown, Scope, SessionCardSummary, SessionState, StoredMachine } from "./types";

applyScheme();

const pendingPairingStore = pendingPairingStoreFor(window);
const relayOrigin = pairingRelayOrigin(document.querySelector<HTMLMetaElement>('meta[name="cas-pairing-relay-origin"]')?.content ?? null);
const explorerBase = explorerOrigin(document.querySelector<HTMLMetaElement>('meta[name="cas-operator-inbox-origin"]')?.content);
const arrivedFragment = readPairingFragment(window.location, window.history, pendingPairingStore);
let pendingPairing: PendingPairing | null = arrivedFragment.kind === "fragment" ? arrivedFragment.fragment : null;
let pairDialogAutoOpen = pendingPairing !== null || arrivedFragment.kind === "invalid";
let pairingArrivalNotice = arrivedFragment.kind === "invalid" ? INVALID_PAIRING_LINK_MESSAGE : "";
if (!pendingPairing) {
  const stored = pendingPairingStore.loadOutcome();
  if (stored.kind === "pending") pendingPairing = stored.value;
  if (stored.kind === "expired" && !pairingArrivalNotice) {
    pairingArrivalNotice = EXPIRED_PAIRING_INVITATION_MESSAGE;
    pairDialogAutoOpen = true;
  }
}
const pairingOperations = new PairingOperationCoordinator();
const pairingCancellations = new PairingCancellationTracker();
const app = document.querySelector<HTMLDivElement>("#app")!;
const supervisorCommands = new Map<string, SupervisorCommandSession>();
let pendingCardCommand: { machineId: string; session: string; birth?: string; command: "mcp" | "finish"; reloadNow?: boolean; queuedReloadRef?: string; asked: boolean } | undefined;
let slashCommands: { input: HTMLTextAreaElement; thread: string; palette: SlashCommands } | undefined;
function supervisorCommandSession(machineId: string, session: string): SupervisorCommandSession {
  const key = sessionKey(machineId, session);
  let commands = supervisorCommands.get(key);
  if (!commands) {
    commands = new SupervisorCommandSession({
      unavailable: () => supervisorCommandUnavailable(machineId, session),
      birth: () => sessions.get(machineId)?.find(item => item.name === session)?.started_at,
      control: async () => {
        const reason = supervisorCommandUnavailable(machineId, session); if (reason) throw new Error(reason);
        if (!leases.get(key)?.held_by_me) {
          const lease = await requestPaneControl(machineId, session).catch(async error => {
            if (!(error instanceof HubRequestError) || error.code !== "lease_unavailable") throw error;
            const current = await connections.get(machineId)?.lease(session).catch(() => undefined);
            if (!current || !current.controller_label || current.held_by_me) throw error;
            return current;
          });
          if (!lease.held_by_me) throw new Error(lease.controller_label ? `${lease.controller_label} controls this session. Wait until it releases control.` : "Could not take control of this session.");
        }
      },
      send: message => connections.get(machineId)?.send(session, message) ?? false,
      changed: () => {
        if (slashCommands?.thread === key) slashCommands.palette.reconcile();
        updateConversationViews(); renderConversationList();
      },
      clearDraft: original => clearCommandDraft(key, original),
      completed: origin => {
        if (slashCommands?.thread === key) slashCommands.palette.returnFocus(origin);
        countUsage("supervisor.command");
      },
      settled: receipt => toast(receipt.detail, { thread: key }),
      readRetained: async ref => {
        if (!hubSupports(machineId, "retained_command_receipts")) return undefined;
        try { return await connections.get(machineId)?.retainedCommandReceipt(session, ref); }
        catch (error) { return error instanceof HubRequestError && (error.status === 409 || error.status === 503) ? "retry" : undefined; }
      },
    });
    supervisorCommands.set(key, commands);
  }
  return commands;
}
function supervisorCommandUnavailable(machineId: string, session: string): string | undefined {
  const machine = machines.get(machineId);
  if (!machine || selectedMachineId !== machineId || selectedSession !== session) return "Open this conversation to run a command.";
  if (sessions.get(machineId)?.find(item => item.name === session)?.ended) return "This session ended. Start or resume a supervisor from New session.";
  if (!hubSupports(machineId, "supervisor_commands") || !supervisorCommands.get(sessionKey(machineId, session))?.supported) return "Commands need an updated hub and supervisor session.";
  if (!machine.scopes.includes("pane-input")) return "This browser was paired without command control. Pair again with pane:input.";
  if (conversationConnection(machineId, session)?.phase !== "live") return "Commands work once the conversation is connected.";
  return undefined;
}
async function requestCardCommand(row: ConversationRow, command: "mcp" | "finish"): Promise<void> {
  const item = sessions.get(row.machineId)?.find(item => item.name === row.session);
  if (!item || !sessionRunning(item)) return;
  pendingCardCommand = {
    machineId: row.machineId, session: row.session, birth: item.started_at, command,
    reloadNow: Boolean(row.queuedReloadReason && !row.queuedReloadRequiresRestart),
    queuedReloadRef: command === "mcp" && canReloadNow(row.reloadReceipt) ? row.reloadReceipt?.client_ref : undefined,
    asked: command === "mcp" && row.reloadCommand !== undefined,
  };
  renderConversationList();
  try {
    if (selectedMachineId !== row.machineId || selectedSession !== row.session || conversationConnection(row.machineId, row.session)?.phase !== "live") await openSession(row.machineId, row.session);
    runPendingCardCommand(row.machineId, row.session);
  } catch (error) {
    if (pendingCardCommand?.machineId === row.machineId && pendingCardCommand.session === row.session) pendingCardCommand = undefined;
    toast(String(error), { failure: true }); renderConversationList();
  }
}
const STANDBY_RESUME_MESSAGE = "Resume from standby.";
async function resumeStandby(row: ConversationRow): Promise<void> {
  const item = sessions.get(row.machineId)?.find(candidate => candidate.name === row.session);
  if (!item || item.ended) return;
  try {
    if (selectedMachineId !== row.machineId || selectedSession !== row.session) await openSession(row.machineId, row.session);
    await submitSupervisorMessage({ text: STANDBY_RESUME_MESSAGE });
    void connections.get(row.machineId)?.refreshSessions();
  } catch (error) {
    toast(String(error), { failure: true });
  }
}
function runPendingCardCommand(machineId: string, session: string): void {
  const intent = pendingCardCommand;
  if (!intent || intent.machineId !== machineId || intent.session !== session) return;
  const current = sessions.get(machineId)?.find(item => item.name === session);
  if (selectedMachineId !== machineId || selectedSession !== session || !current || current.ended || current.started_at !== intent.birth) {
    pendingCardCommand = undefined; renderConversationList(); return;
  }
  if (conversationConnection(machineId, session)?.phase !== "live") return;
  pendingCardCommand = undefined;
  const commands = supervisorCommandSession(machineId, session);
  if (intent.queuedReloadRef) {
    void commands.step(intent.queuedReloadRef, "reload_now")
      .catch(error => { toast(String(error), { failure: true }); renderConversationList(); });
    return;
  }
  const entry = commands.entries.find(item => item.id === intent.command);
  if (intent.command === "finish") {
    const reason = supervisorCommandUnavailable(machineId, session);
    if (reason || !entry?.available || commands.intent) {
      toast(reason ?? entry?.reason ?? (commands.intent ? "Finish was not sent. Complete the pending command first." : "Finish is unavailable for this supervisor."), { failure: true });
      renderConversationList();
      return;
    }
  }
  if (entry && !entry.available) { toast(entry.reason ?? "Reload Cassy is not available for this supervisor."); renderConversationList(); return; }
  const asks = entry !== undefined && confirmText(entry, current.harness) !== undefined;
  if (intent.command === "finish" || (asks && !intent.asked)) {
    const input = document.querySelector<HTMLTextAreaElement>("#message-text");
    if (input) bindSlashCommands(input);
    commands.choose(intent.command, true, "header");
    return;
  }
  void commands.run("mcp", asks || (intent.reloadNow === true && current.harness === "opencode"))
    .then(() => countUsage("supervisor.command"))
    .catch(error => { toast(String(error), { failure: true }); renderConversationList(); });
}
function selectedSupervisorSession(): HubSession | undefined {
  return selectedMachineId && selectedSession ? sessions.get(selectedMachineId)?.find(item => item.name === selectedSession) : undefined;
}
function supervisorControlState(machineId: string, session: string, item: HubSession | undefined): ConversationShellModel["controls"] {
  const entries = supervisorCommands.get(sessionKey(machineId, session))?.entries ?? [];
  if (!entries.some(entry => entry.available)) return undefined;
  return { model: entries.some(entry => entry.id === "model" && entry.available), usage: entries.some(entry => entry.id === "usage" && entry.available), usageText: usagePillText(item?.usage) };
}
let controlsPanel: ControlsPanel | undefined;
let controlsPanelLoading: Promise<ControlsPanel> | undefined;
function openControls(view: ControlView, enter?: "first" | "last", forceOpen?: boolean, toggle = false): void {
  if (controlsPanel) {
    if (toggle) controlsPanel.toggle(view, enter, forceOpen); else controlsPanel.show(view, enter);
    return;
  }
  const machine = selectedMachineId;
  const session = selectedSession;
  controlsPanelLoading ??= import("./supervisor-controls").then(({ ControlsPanel }) => new ControlsPanel({
    harness: () => selectedSupervisorSession()?.harness,
    models: async () => {
      const machineId = selectedMachineId; const session = selectedSession;
      const connection = machineId && session ? connections.get(machineId) : undefined;
      if (!connection || !session) throw new Error("Open a conversation to read its models.");
      return connection.sessionModels(session);
    },
    usage: () => selectedSupervisorSession()?.usage,
    unavailable: () => selectedMachineId && selectedSession ? supervisorCommandUnavailable(selectedMachineId, selectedSession) : "Open a conversation to pick a model.",
    sheet: phoneLayout,
    pick: pick => {
      const machineId = selectedMachineId; const session = selectedSession;
      const input = document.querySelector<HTMLTextAreaElement>("#message-text");
      if (!machineId || !session || !input) return;
      bindSlashCommands(input);
      controlsPanel?.close();
      supervisorCommandSession(machineId, session).choose("model", false, "header", { pick });
    },
    readFromHarness: () => {
      const machineId = selectedMachineId; const session = selectedSession;
      const commands = machineId && session ? supervisorCommands.get(sessionKey(machineId, session)) : undefined;
      const input = document.querySelector<HTMLTextAreaElement>("#message-text");
      if (!machineId || !session || !commands || !input || selectedSupervisorSession()?.harness !== "grok" || !commands.entries.some(entry => entry.id === "usage" && entry.available)) return undefined;
      return () => { bindSlashCommands(input); commands.choose("usage", false, "header"); };
    },
    refreshUsage: () => { if (selectedMachineId) void connections.get(selectedMachineId)?.refreshSessions(); },
  }));
  void controlsPanelLoading.then(panel => {
    controlsPanel ??= panel;
    if (machine === selectedMachineId && session === selectedSession) panel.show(view, enter);
  }).catch(() => {
    controlsPanelLoading = undefined;
    toast("Could not open supervisor controls. Try again or reload Commander.", { failure: true });
  });
}

function syncControls(): void {
  const item = selectedSupervisorSession();
  const controls = selectedMachineId && selectedSession ? supervisorControlState(selectedMachineId, selectedSession, item) : undefined;
  if (syncModelControls(document, { harness: item?.harness, model: item?.model, effort: item?.effort, controls })) {
    bindControls();
    scheduleConversationLayout();
  }
  const words = { model: modelLabel(item?.harness, item?.model, item?.effort), usage: usagePillText(item?.usage) };
  for (const [kind, text] of Object.entries(words)) {
    for (const [id, part] of [[`conversation-${kind}-pill`, ".pill-text"], [`conversation-${kind}-row`, ".control-value"]] as const) {
      const control = document.getElementById(id);
      if (!control || !text) continue;
      control.querySelector(part)!.textContent = text;
      control.setAttribute("aria-label", `${kind === "model" ? "Model" : "Usage"}: ${text}`);
    }
  }
  controlsPanel?.reconcile();
}
function bindControls(): void {
  for (const view of ["model", "usage"] as const) {
    for (const control of document.querySelectorAll<HTMLElement>(`#conversation-${view}-pill, #conversation-${view}-row`)) {
      menuButton(control, false, (enter, forceOpen) => openControls(view, enter, forceOpen, true), "dialog");
    }
  }
}
function bindSlashCommands(input: HTMLTextAreaElement): void {
  const machineId = selectedMachineId; const session = selectedSession;
  if (!machineId || !session) return;
  const thread = sessionKey(machineId, session);
  if (slashCommands?.input === input && slashCommands.thread === thread) return;
  slashCommands?.palette.dispose();
  const palette = new SlashCommands(input, {
    harness: () => sessions.get(machineId)?.find(item => item.name === session)?.harness,
    unavailable: () => supervisorCommandUnavailable(machineId, session),
    label: () => supervisorPhrase(machineId, session),
    session: supervisorCommandSession(machineId, session),
    openControl: openControls,
  });
  slashCommands = { input, thread, palette };
}

bindKeyboardViewport(window);
window.addEventListener("resize", () => syncComposing());
window.visualViewport?.addEventListener("resize", () => syncComposing());
const installationAccess = new InstallationAccess(installationStore, catalog);
const machines = new Map<string, StoredMachine>();
let machineCatalogLoaded = false;
const sessions = new Map<string, HubSession[]>();
const workerHosts = new Map<string, HubSession[]>();
const catalogExpiresAt = new Map<string, number>();
const catalogExpiryTimers = new Map<string, number>();
const fleetCatalogUpdatedAt = new Map<string, string>();
const connections = new Map<string, HubConnectionSupervisor>();
const connectionStates = new Map<string, ConnectionState>();
const themes = new ThemeController({
  hubs: () => [...machines.keys()].filter(id => connectionStates.get(id)?.phase === "live"),
  read: id => connections.get(id)!.theme(),
  image: (id, image) => connections.get(id)!.themeImage(image),
  scene: (id, theme) => connections.get(id)!.themeScene(theme),
  write: (id, body) => connections.get(id)!.writeTheme(body),
  revert: (id, to) => connections.get(id)!.revertTheme(to),
  library: (id, signal) => connections.get(id)!.themeLibrary(signal),
  libraryChoice: (id, body, signal) => connections.get(id)!.themeLibraryChoice(body, signal),
  libraryThumbnail: (id, picture, signal) => connections.get(id)!.themeLibraryThumbnail(picture, signal),
});
themes.onChange(() => renderThemeChip());
const lastLiveAt = new Map<string, number>();
const attachStates = new Map<string, AttachSnapshot>();
const sessionsEverLive = new Set<string>();
const INTERRUPTED_LABELS = new Set(["Reconnecting", "Unreachable", "Needs pairing", UNSTEADY, CANT_REACH_RETRYING, BROWSER_BLOCKED, BROWSER_UNSUPPORTED]);
const machineInfo = new Map<string, HubMachineInfo | undefined>();
const statuses = new Map<string, Record<string, unknown>>();
const statusReceivedAt = new Map<string, number>();
const statusReceivedWall = new Map<string, number>();
const statusPending = new Set<string>();
const statusFailures = new Set<string>();
const leases = new Map<string, LeaseState>();
const mountedThreads = new Set<string>();
installAttentionObjects();
const conversationViews = new Map<string, ConversationView>();
function threadOf(context: TurnRenderContext): { machineId: string; session: string } | undefined {
  const entry = [...conversationHistories].find(([, history]) => history === context.history);
  if (!entry) return undefined;
  const separator = entry[0].indexOf(":");
  return { machineId: entry[0].slice(0, separator), session: entry[0].slice(separator + 1) };
}
installAttachmentSheet((sheet, file, context) => {
  const thread = threadOf(context);
  if (!thread) return sheet;
  const available = () => connectionStates.get(thread.machineId)?.phase === "live";
  const fetchFile = async (entry: ArtifactRef): Promise<ArtifactViewResult | undefined> => {
    const connection = available() ? connections.get(thread.machineId) : undefined;
    if (!connection || !isVisualPage(entry)) return connection?.artifactPreview(thread.session, entry.artifact_id);
    const ticket = await visualPageView(thread.machineId, thread.session, entry.artifact_id);
    return ticket ? { ok: true, view: { artifact_id: entry.artifact_id, url: ticket.url } } : connection.visualPage(thread.session, entry.artifact_id);
  };
  const fetchOriginal = async (entry: ArtifactRef) => isVisualPage(entry) || context.turn.event.kind === "send" ? fetchFile(entry) : connections.get(thread.machineId)?.artifactView(thread.session, entry.artifact_id);
  const explain = (refusal: Extract<ArtifactViewResult, { ok: false }>) => artifactOpenFailure(refusal, machines.get(thread.machineId)?.label ?? "that machine", artifactMachineReach(thread.machineId));
  return inlineAttachment(sheet, file, () => fetchFile(file), { machineId: thread.machineId, available, gallery: () => stageItems(context.reply.attachments ?? [], fetchFile, fetchOriginal, async (entry) => connections.get(thread.machineId)?.artifactPreview(thread.session, entry.artifact_id)), explain });
}, async (artifactId, context) => {
  const thread = threadOf(context);
  return thread ? (await visualPageView(thread.machineId, thread.session, artifactId))?.url : undefined;
}, async (file, context) => {
  const thread = threadOf(context);
  const saved = await downloadArtifact(document, async () => thread && connections.get(thread.machineId)?.artifactPreview(thread.session, file.artifact_id), file.name);
  return saved.ok ? undefined : downloadFailure(saved);
});
const replyImageViews = new Map<string, { view: Promise<ArtifactViewResult | undefined>; until: number }>();
registerReplyImageResolver((reference, context, page) => {
  const thread = threadOf(context);
  const connection = thread && connectionStates.get(thread.machineId)?.phase === "live" ? connections.get(thread.machineId) : undefined;
  if (!thread || !connection) return Promise.resolve(undefined);
  if (page) return visualPageView(thread.machineId, thread.session, reference).then((ticket) => ticket && { ok: true, view: { artifact_id: reference, url: ticket.url, expires_at: new Date(ticket.until).toISOString() } });
  const key = JSON.stringify([thread.machineId, thread.session, reference]);
  const cached = replyImageViews.get(key);
  if (cached && cached.until > Date.now()) return cached.view;
  const entry = { view: connection.artifactPreview(thread.session, reference).catch(() => undefined), until: Date.now() + 60_000 };
  replyImageViews.set(key, entry);
  void entry.view.then(result => {
    if (!result?.ok) replyImageViews.delete(key);
    else if (result.view.expires_at) entry.until = Date.parse(result.view.expires_at) - 5_000;
  });
  return entry.view;
});
/** A restarted hub honours none of its earlier tickets, whatever expiry they carry. */
function forgetFileTickets(): void { replyImageViews.clear(); visualPageTickets.clear(); }
const conversationHistories = new Map<string, ConversationHistory>();
const workPicture = new WorkPicture({
  transport: (machineId) => connections.get(machineId),
  repaintThread: (machineId, session) => {
    const key = sessionKey(machineId, session);
    for (const [viewKey, view] of conversationViews) if (viewKey === key || viewKey.startsWith(`${key}:`)) view.update();
  },
  repaintTimeline: () => syncWorkerTimeline(),
  storage: (() => { try { return window.localStorage; } catch { return undefined; } })(),
});
const readReplies = new Map<string, number>();
let conversationRows: ConversationRow[] = [];
let conversationSearchQuery = "";
const conversationList = new ProjectNavigation();
const latestRelease = new LatestRelease();
let fireworkShows: Promise<import("./firework-show").FireworkShows> | undefined;
function loadFireworks(): Promise<import("./firework-show").FireworkShows> {
  return fireworkShows ??= import("./firework-show").then(({ FireworkShows }) => new FireworkShows()).catch(error => {
    fireworkShows = undefined;
    throw error;
  });
}
const releaseFirework = new ReleaseFirework(loadFireworks);
const fireworkPicker = new FireworkPicker(() => {
  const live = (id: string) => connectionStates.get(id)?.phase === "live";
  const active = selectedMachineId;
  const id = active && (selectedSession || live(active)) ? active : [...machines.keys()].find(live) ?? active;
  const machine = id === undefined ? undefined : machines.get(id);
  const connection = id === undefined ? undefined : connections.get(id);
  return machine && connection ? { id: machine.id, label: machine.label, connection } : undefined;
});
const reloadForHubBuild = (() => {
  try {
    return watchHubBuild({ loaded: __HUB_VERSION__, session: window.sessionStorage, holdsWords: reloadWouldLoseWords, reload: () => location.reload() });
  } catch { return undefined; }
})();
const pendingSubmissions = new Set<string>();
const submissionTurns = new Map<string, Promise<void>>();
const submittingDrafts = new SubmittingDrafts();
function conversationHistory(key: string, session?: string): ConversationHistory {
  let history = conversationHistories.get(key);
  if (!history) {
    history = new ConversationHistory();
    for (const id of loadDismissedAsks(dismissedAskStorage(), key)) history.dismissAsk(id);
    const seen = storedArrivals.get(key);
    if (seen && !conversationPersistenceBlocked.has(key.slice(0, key.indexOf(":")))) history.seedArrivals(seen);
    conversationHistories.set(key, history);
  }
  if (session !== undefined) history.currentSession = session;
  return history;
}
function dismissedAskStorage(): DismissedAsksStorage | undefined {
  try { return window.localStorage; } catch { return undefined; }
}
const conversationHistoryPages = new Map<string, HistoryPageState>();
function conversationHistoryPage(key: string): HistoryPageState {
  let page = conversationHistoryPages.get(key);
  if (!page) {
    page = new HistoryPageState();
    conversationHistoryPages.set(key, page);
  }
  return page;
}
function updateConversationViews(): void { for (const view of conversationViews.values()) view.update(); syncConversationContext(); persistPendingSends(); persistArrivals(); syncEarlyThread(); }
let replyPresentationFrame: number | undefined;
function scheduleReplyPresentation(): void {
  if (replyPresentationFrame !== undefined) return;
  replyPresentationFrame = requestAnimationFrame(() => window.setTimeout(() => {
    replyPresentationFrame = undefined;
    updateConversationViews();
    renderConversationList();
  }, 0));
}
let contextProgress = false;
const allProgressTasks = new Set<string>();
let revealedPhoneNotice: object | undefined;
let contextAttention = 0;
function syncConversationContext(): void {
  if (!selectedMachineId || !selectedSession) {
    contextProgress = false;
    contextAttention = 0;
    syncContextRail(document, { history: undefined, progress: false, attention: 0 });
    return;
  }
  scheduleConversationLayout();
  if (phoneLayout() && !contextSheetOpen()) return;
  const history = conversationHistories.get(sessionKey(selectedMachineId, selectedSession));
  syncContextRail(document, { history, progress: contextProgress || progressSheetOpen(), attention: contextAttention });
}

let conversationLayoutFrame: number | undefined;
function scheduleConversationLayout(): void {
  if (conversationLayoutFrame !== undefined) return;
  conversationLayoutFrame = requestAnimationFrame(() => {
    conversationLayoutFrame = undefined;
    const list = document.querySelector<HTMLElement>("#conversation-list");
    if (list && !(phoneLayout() && selectedSession)) keepConversationListPlace(list, selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined);
    fitConversationHost(document);
    controlsPanel?.follow();
  });
}

window.addEventListener("resize", scheduleConversationLayout);
let workingRefresh: ReturnType<typeof setTimeout> | undefined;
function refreshWorkingLines(): void {
  for (const view of conversationViews.values()) view.refreshWorking();
  if (workingRefresh !== undefined) clearTimeout(workingRefresh);
  workingRefresh = setTimeout(() => { workingRefresh = undefined; for (const view of conversationViews.values()) view.refreshWorking(); }, WORKING_WINDOW_MS + 250);
}
let lastShellSignature: string | undefined;
let lastPairingView: string | undefined;
// setTimeout, not queueMicrotask: the click event a pointerup is about to
// produce is dispatched in the same task, so only a macrotask lands after it.
const TOUCH_CLICK_WINDOW_MS = 600;
const deferredRender = new DeferredRenderScheduler({
  render: () => render(),
  afterGesture: (run) => window.setTimeout(run, 0),
  touchWindow: (run) => window.setTimeout(run, TOUCH_CLICK_WINDOW_MS),
});
const sessionStates = new Map<string, SessionState>();
export const sessionSummaries = new Map<string, SessionCardSummary>();
const paneOutput = new Map<string, Uint8Array>();
const paneLastActivity = new Map<string, number>();
const WORKING_WINDOW_MS = 30_000;
const leaseHeartbeats = new Map<string, number>();
const leaseExpiryTimers = new Map<string, number>();
const paneLeaseEpochs = new Map<string, number>();
const paneLeaseChanges = new Map<string, Promise<unknown>>();
const FOREIGN_LEASE_RECHECK_MS = 5_000;
let attention: AttentionItem[] = [];
const newCriticalAttentionIds = new Set<string>();
const reclassifiedAttentionIds = new Set<string>();
let selectedMachineId: string | undefined;
let selectedSession: string | undefined;
let selection: SelectionState = { history: [] };
let restoreTarget: SessionSelection | undefined;
let openAfterPairing: string | undefined;
let pairingStatus = pendingPairing?.kind === "relay-request" ? "Waiting for a machine to claim the code…" : pairingArrivalNotice;
let pairingCleanupFailed = false;
const firstConnections = new FirstConnectionAnnouncer();
let pairingCleanupContext: CleanupStepContext = { cause: "cancel", storeOpen: false, rollbackPending: false };
let exchangeOperationGeneration: number | undefined;
let pairingPollTimer: number | undefined;
let pairingCountdownTimer: number | undefined;
let connectionViewTicker: number | undefined;
let pairingCreateInFlight = false;
let pairingExchangeInFlight = false;
let pairingDraft = createPairingDraft(location.origin, preselectedScopes(pendingPairing), pendingPairing?.kind === "invitation" ? pendingPairing : undefined);
const revealDormant = dormantRevealed(location.search, workerVisibilityStorage());
let commandPaletteOpen = false;
let paletteInfoItems: ReadonlySet<AttentionItem> = new Set();
let commandPaletteOpener: HTMLElement | undefined;
let applyHeaderMenuLayout: (() => void) | undefined;
let commandPaletteOpenedByTouch = false;
let speechCapability: SpeechInputCapability | undefined;
let speechDetectionStarted = false;
let speechController: SpeechDictationController | undefined;
let speechInputState: SpeechInputState = "idle";
let speechInputDetail = "";
let speechWroteThisRun = false;
let draftDictated = false;
let messageDelivery: { session: string; target: string; clientRef: string } | undefined;
let editingRefused: { threadKey: string; id: string } | undefined;
let messageStatus: { session: string | undefined; text: string; tone: "info" | "error"; transport?: boolean; held?: boolean } | undefined;

const browserNotice = unsupportedBrowserNotice(browserSupport());

const phoneViewport = window.matchMedia(PHONE_MEDIA_QUERY);
function phoneLayout(): boolean { return phoneViewport.matches; }
function keyboardHintOffered(): boolean { return window.matchMedia(KEYBOARD_HINT_MEDIA_QUERY).matches; }

function releaseThread(key: string): void {
  conversationViews.get(key)?.dispose();
  conversationViews.delete(key);
  mountedThreads.delete(key);
  syncRawOutput();
}

function mountConversation(key: string, mount: HTMLElement): void {
  let conversation = conversationViews.get(key);
  if (!conversation) {
    const threadKey = sessionKey(selectedMachineId!, selectedSession!);
    const threadMachineId = selectedMachineId!, threadSession = selectedSession!;
    const hubSession = sessions.get(selectedMachineId!)?.find((item) => item.name === selectedSession);
    const target = supervisorTarget(hubSession) || "Supervisor";
    const history = conversationHistory(threadKey, threadSession);
    const working = (): boolean => supervisorWorking(
      history,
      connectionStates.get(threadMachineId),
      [...paneLastActivity].some(([paneId, at]) => paneId.startsWith(`${threadKey}:`) && Date.now() - at < WORKING_WINDOW_MS),
    );
    conversation = new ConversationView(document, history, {
      supervisor: target,
      retryStorage: reply => {
        const machine = machines.get(threadMachineId);
        if (machine) void persistDeviceReply(machine, threadSession, reply);
      },
      machine: machines.get(selectedMachineId!)?.label,
      project: hubSession?.project_name?.trim() || projectTitle(hubSession?.project_dir),
      harness: () => sessions.get(threadMachineId)?.find((item) => item.name === threadSession)?.harness,
      header: false,
      sessionEnd: () => sessions.get(threadMachineId)?.find((item) => item.name === threadSession)?.ended,
      working,
      pairing: () => { const card = pairingCards.get(threadKey); return card && { ...card, expired: pairingExpired(card) }; },
      pairingHandlers: {
        copy: (url) => navigator.clipboard.writeText(url).then(() => true, () => false),
        dismiss: () => { pairingCards.delete(threadKey); repaintPairing(threadKey); },
        again: () => createPairingLink(threadMachineId, threadSession),
      },
      phase: () => livePhase(statuses.get(threadKey)?.supervisor_phase, {
        connected: conversationConnection(threadMachineId, threadSession)?.phase === "live" && !conversationConnection(threadMachineId, threadSession)?.authFailure,
        stale: statusFailures.has(threadKey) || conversationConnection(threadMachineId, threadSession)?.degraded === true,
        waiting: waitingOnOperator(history) > 0,
        daemonRunning: (statuses.get(threadKey)?.session as { is_running?: boolean } | undefined)?.is_running,
        working: working(),
        now: performance.now(), receivedAt: statusReceivedAt.get(threadKey),
      }),
      editMessage: (text, send) => {
        const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
        if (!composer || composer.dataset.threadKey !== threadKey) return;
        if (composer.value.trim()) { showComposerStatus("Your draft already has text. Clear it before editing the refused message.", "info"); composer.focus(); return; }
        if (composerUploads?.draftFor(threadKey).hasFiles()) { showComposerStatus("Your draft already has files. Remove them before editing the refused message.", "info"); composer.focus(); return; }
        const restore = (draftText: string) => {
          if (!composer.isConnected || composer.value.trim()) return;
          composer.value = draftText; composer.dispatchEvent(new Event("input")); composer.focus();
          editingRefused = { threadKey, id: send.id };
        };
        if (!sentAttachments(text).attachments.length) { restore(text); return; }
        if (pendingSubmissions.has(threadKey)) { showComposerStatus("Wait for this send before editing the refused message.", "info"); return; }
        void loadComposerUploads().then(module => {
          const draft = module.draftFor(threadKey);
          const root = composer.closest<HTMLElement>(".message");
          if (root?.isConnected) draft.bind(root);
          restore(draft.restoreSent(text));
        }).catch(() => showComposerStatus("Couldn't reopen the files of the refused message. Try Edit again.", "error"));
      },
      respond: (ask, text) => {
        if (selectedMachineId !== threadMachineId || selectedSession !== threadSession) return;
        return submitSupervisorMessage({ text, replyTo: ask.notification_id });
      },
      tasks: () => {
        const status = statuses.get(threadKey);
        return [...((status?.tasks_in_progress as ProgressTask[]) ?? []), ...((status?.tasks_ready as ProgressTask[]) ?? []), ...((status?.epics as ProgressTask[]) ?? [])];
      },
      openTask: id => {
        if (selectedMachineId !== threadMachineId || selectedSession !== threadSession) return;
        allProgressTasks.add(`${threadMachineId}:${threadSession}`);
        renderStatus(statuses.get(threadKey));
        openProgressSheet();
        const row = document.querySelector<HTMLElement>(`[data-progress-task="${CSS.escape(id)}"]`);
        row?.scrollIntoView({ block: "center" });
        row?.focus({ preventScroll: true });
      },
      answerSecret: async (request, answer) => {
        const connection = connections.get(threadMachineId);
        if (!connection) throw new Error("The machine is disconnected. Reconnect, then save again.");
        try {
          return await connection.answerSecret(threadSession, request.notification_id, answer);
        } catch (error) {
          if (error instanceof HubRequestError && error.detail) throw new Error(error.detail);
          if (error instanceof AuthenticationError && error.kind === "scope-mismatch") throw new Error("This device cannot answer secret requests: its pairing needs message:send.");
          throw error;
        }
      },
      retryMessage: (send) => { void submitSupervisorMessage({ text: send.text, replyTo: send.replyTo, retryOf: send.id }); },
      cancelMessage: (send) => { void cancelWaitingMessage(threadMachineId, threadSession, send.id); },
      takeControl: () => { void takeControlForRefused(threadMachineId, threadSession); },
      controlHeld: () => controlTakenAfterRefusal.has(threadKey) && leases.get(threadKey)?.held_by_me === true,
      sessionLive: () => conversationConnection(threadMachineId, threadSession)?.phase === "live",
      commandReceipts: () => supervisorCommandSession(threadMachineId, threadSession).visibleReceipts,
      commandDismiss: ref => { void supervisorCommandSession(threadMachineId, threadSession).dismiss(ref).catch(error => toast(String(error), { thread: threadKey, failure: true })); },
      commandStep: (ref, key) => { void supervisorCommandSession(threadMachineId, threadSession).step(ref, key).catch(error => toast(String(error), { thread: threadKey, failure: true })); },
      controlHolder: () => {
        const lease = leases.get(threadKey);
        const machine = machines.get(threadMachineId);
        return lease && !lease.held_by_me && lease.controller_label && !machine?.scopes.includes("hub-admin")
          ? lease.controller_label
          : undefined;
      },
      dismissalsChanged: () => {
        saveDismissedAsks(dismissedAskStorage(), threadKey, history.dismissedAskIds());
        if (messageStatus?.session === threadKey && messageStatus.text === REFUSED_SEE_ABOVE && !history.visibleEvents().some((event) => event.kind === "send" && history.isFailedSend(event.value))) clearComposerStatus();
        renderConversationList();
        syncConversationContext();
      },
      activity: () => sessionActivity(threadMachineId, threadSession),
      connection: () => conversationHeaderLabel(threadMachineId, threadSession),
      hasEarlier: () => conversationHistoryPage(threadKey).hasEarlier,
      loadingEarlier: () => conversationHistoryPage(threadKey).loading,
      loadingHistory: () => {
        const page = conversationHistoryPage(threadKey);
        return !page.loaded && !page.unavailable && !page.failure;
      },
      historyError: () => conversationHistoryPage(threadKey).failure,
      retryHistory: () => {
        const page = conversationHistoryPage(threadKey);
        if (page.failure) connections.get(threadMachineId)?.requestConversationHistory(threadSession, page.failure.before);
      },
      openingSince: () => conversationOpenedAt.get(threadKey),
      historyEnd: () => {
        const page = conversationHistoryPage(threadKey);
        return page.loaded && !page.hasEarlier;
      },
      work: () => workPicture.threadWork(threadMachineId, threadSession),
      workRows: workPicture.rows(threadMachineId, threadSession),
      loadEarlier: (source) => {
        if (source === "scroll") countUsage("history.scroll_older");
        const page = conversationHistoryPage(threadKey);
        if (page.loading || page.nextBefore === undefined) return;
        page.loading = true;
        updateConversationViews();
        const sent = connections.get(selectedMachineId!)?.requestConversationHistory(selectedSession!, page.nextBefore);
        if (!sent) {
          page.loading = false;
          updateConversationViews();
        }
      },
    });
    conversationViews.set(key, conversation);
  }
  workPicture.watchThread(selectedMachineId, selectedSession);
  if (conversation.element.parentElement !== mount) mount.append(conversation.element);
  const composerSlot = document.querySelector<HTMLElement>("#conversation-composer-slot");
  if (composerSlot && conversation.pinned.parentElement !== composerSlot) composerSlot.prepend(conversation.pinned);
  if (composerSlot && conversation.unsent.parentElement !== composerSlot) composerSlot.prepend(conversation.unsent);
  if (composerSlot && conversation.jump.parentElement !== composerSlot) composerSlot.prepend(conversation.jump);
  conversation.requestUpdate();
}

const EARLY_THREAD = "early-thread";
const earlyThreadKey = (threadKey: string): string => `${threadKey}:${EARLY_THREAD}`;

function syncEarlyThread(): void {
  const grid = document.querySelector<HTMLElement>("#conversation-stage");
  const threadKey = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
  const wanted = Boolean(grid && threadKey && grid.dataset.sessionKey === threadKey)
    && (Boolean(sessions.get(selectedMachineId!)?.find((item) => item.name === selectedSession)?.ended && !grid?.querySelector(":scope > .conversation-thread-slot")) || threadBeforePanes({ placeholder: gridPlaceholder(grid!), history: conversationHistories.get(threadKey!) }));
  for (const [key, view] of [...conversationViews]) {
    if (!key.endsWith(`:${EARLY_THREAD}`) || (wanted && key === earlyThreadKey(threadKey!))) continue;
    const active = document.activeElement;
    if (active && view.element.contains(active)) {
      landFocus([focusTargets.thread, focusTargets.conversationBack], { keep: true, nextTask: true, waitMs: 2_000, since: active });
    }
    view.dispose();
    conversationViews.delete(key);
  }
  const existing = grid?.querySelector<HTMLElement>(":scope > .conversation-early") ?? undefined;
  if (!wanted) { existing?.remove(); grid?.classList.remove("has-early-thread"); return; }
  let mount = existing;
  if (!mount) {
    mount = document.createElement("div");
    mount.className = "conversation-mount conversation-early";
    grid!.prepend(mount);
    grid!.classList.add("has-early-thread");
  }
  mountConversation(earlyThreadKey(threadKey!), mount);
}

function sessionKey(machineId: string, session: string): string { return `${machineId}:${session}`; }
function paneKey(machineId: string, session: string, pane: string): string { return `${machineId}:${session}:${pane}`; }
function activeConnection(): HubConnectionSupervisor | undefined { return selectedMachineId ? connections.get(selectedMachineId) : undefined; }

function workerVisibilityStorage(): SelectionStorage | undefined {
  try { return window.localStorage; } catch { return undefined; }
}

function setDormantRevealed(next: boolean): void {
  saveDormantRevealed(workerVisibilityStorage(), next);
  const route = `${location.pathname}${dormantRoute(location.search, next)}${location.hash}`;
  location.assign(route);
}

function remoteWorkers(machineId: string, session: HubSession): { name: string; host: string }[] {
  const owner = machineInfo.get(machineId)?.factory_machine;
  if (!owner) return [];
  return [...workerHosts].flatMap(([id, hosts]) => {
    const machine = machines.get(id);
    if (!machine || connectionStates.get(id)?.phase !== "live" || Date.now() >= (catalogExpiresAt.get(id) ?? 0)) return [];
    return hosts.flatMap(({ worker_host, workers }) =>
      worker_host?.machine === owner && worker_host.session === session.name && worker_host.name === session.supervisor
        ? workers.map(name => ({ name, host: machineName(machine.label) })) : []);
  });
}

function visibleSessions(machineId: string): HubSession[] {
  const fresh = Date.now() < (catalogExpiresAt.get(machineId) ?? Infinity);
  const kept = !fresh;
  const listed = visibleCatalog(sessions.get(machineId) ?? [], fresh || kept, revealDormant);
  return kept ? listed.map((session) => session.unreachable ? session : { ...session, stale: true }) : listed;
}

function selectionStorage(): SelectionStorage | undefined {
  try { return window.localStorage; } catch { return undefined; }
}

function applySelection(next: SessionSelection | undefined): void {
  if (pendingCardCommand && (next?.machineId !== pendingCardCommand.machineId || next.session !== pendingCardCommand.session)) pendingCardCommand = undefined;
  if (selectedMachineId && selectedSession && (next?.machineId !== selectedMachineId || next.session !== selectedSession)) {
    supervisorCommands.get(sessionKey(selectedMachineId, selectedSession))?.cancel();
    releasePaneControl(selectedMachineId, selectedSession);
  }
  selectedMachineId = next?.machineId;
  selectedSession = next?.session;
  syncFleetSelection();
}

function commitSelection(next: SessionSelection): void {
  restoreTarget = undefined;
  openAfterPairing = undefined;
  selection = selectSelection(selection, next);
  applySelection(next);
  saveStoredSelection(selectionStorage(), next);
}

async function boot(): Promise<void> {
  const checkRelease = async () => { await latestRelease.check(); renderConversationList(); };
  void checkRelease();
  window.setInterval(() => { void checkRelease(); }, RELEASE_CHECK_INTERVAL);
  const remotePending = await installationAccess.recover(window.fetch.bind(window));
  const stored = remotePending ? await catalog.snapshot() : await catalog.recoverPending();
  const pendingHubs = new Set((await installationStore.list()).filter((r) => r.pending).map((r) => r.id.split("@")[0]));
  for (const machine of stored.machines) if (!pendingHubs.has(machine.id)) machines.set(machine.id, machine);
  watchInstallations((hubId) => {
    void installationStore.list().then(async (records) => {
      if (records.some((r) => r.pending && r.id.split("@")[0] === hubId)) return;
      const { machines: stored } = await catalog.snapshot();
      const current = machines.get(hubId);
      const accepted = stored.find((m) => m.id === hubId && m.baseUrl === current?.baseUrl);
      if (accepted && current && (accepted.credentialGeneration ?? 0) >= (current.credentialGeneration ?? 0)) Object.assign(current, accepted);
    }).catch(() => {  });
  });
  await Promise.all([...machines.keys()].map(loadRemovals));
  machineCatalogLoaded = true;
  void restoreOperatorInbox();
  if (stored.pendingCleanup > 0 || remotePending > 0) {
    pairingCleanupFailed = true;
    pairingCleanupContext = { cause: "cancel", storeOpen: false, rollbackPending: true };
    pairingCancellations.begin(undefined);
    pairingStatus = "Pairing cleanup needs confirmation from the hub. Retry cleanup to restore the previous access.";
  }
  attention = (await attentionStore.list()).toSorted((a, b) => b.createdAt.localeCompare(a.createdAt));
  const lastSelection = loadStoredSelection(selectionStorage());
  const restoredMachineId = lastSelection && machines.has(lastSelection.machineId) ? lastSelection.machineId : undefined;
  selectedMachineId = restoredMachineId ?? machines.keys().next().value;
  if (selectedMachineId) selection = { current: { machineId: selectedMachineId }, history: [] };
  restoreTarget = restoredMachineId && lastSelection?.session ? lastSelection : undefined;
  showCachedCatalogs();
  render();
  if (new URLSearchParams(location.search).get("celebrate") === "1") void releaseFirework.play();
  for (const machine of machines.values()) ensureConnection(machine);
  if (pendingPairing) openPairDialog();
  resumePairingPoll();
}

function openRepairDialog(machineId: string): void {
  const machine = machines.get(machineId);
  const label = machine?.label ?? "this machine";
  if (!pendingPairing && !pairingCleanupFailed) {
    pairingStatus = repairStatus(label, machine?.scopes ?? []);
    const command = repairCommand(machine?.scopes ?? [], location.origin);
    pairingRepairCommand = command ? { status: pairingStatus, command } : undefined;
    render(false);
  }
  openPairDialog();
}

let renderPairDialogMarkup: typeof import("./pair-dialog-markup").pairDialogMarkup | undefined;
let pairingDialogLoading: Promise<void> | undefined;
function appendDialog(markup: string): HTMLDialogElement {
  const template = document.createElement("template");
  setHtml(template, trustedHtml(markup));
  const dialog = template.content.querySelector("dialog")!;
  app.append(dialog);
  return dialog;
}

function openPairDialog(opener?: Element | null): void {
  if (!renderPairDialogMarkup) {
    pairingDialogLoading ??= import("./pair-dialog-markup").then((module) => {
      renderPairDialogMarkup = module.pairDialogMarkup;
      openPairDialog(opener);
    }).catch(() => toast("Could not open pairing. Try again or reload Commander.", { failure: true })).finally(() => {
      pairingDialogLoading = undefined;
    });
    return;
  }
  let dialog = app.querySelector<HTMLDialogElement>("#pair-dialog");
  if (!dialog?.open) {
    dialog?.remove();
    dialog = appendDialog(pairDialogMarkup());
    bindPairDialog();
    openModal(dialog, { opener, fallbackOpener: "#pair-toggle" });
  }
}

watchPairingFragment(window, pendingPairingStore, (fragment) => {
  pairingCancellations.supersede();
  pairingCleanupFailed = false;
  capturePairingDraft();
  pendingPairing = fragment;
  pairingDraft = {
    ...createPairingDraft(location.origin, preselectedScopes(fragment), fragment),
    deviceLabel: pairingDraft.deviceLabel,
    operatorLabel: pairingDraft.operatorLabel,
    email: pairingDraft.email,
  };
  pairingStatus = "";
  render(false);
  openPairDialog();
}, () => {
  if (pendingPairing) return;
  pairingStatus = INVALID_PAIRING_LINK_MESSAGE;
  render();
  openPairDialog();
});

function createConnection(machine: StoredMachine): HubConnectionSupervisor {
  restoreStoredSends(machine);
  return new HubConnectionSupervisor(machine, {
    onNetworkChange: () => { if (machine.id === selectedMachineId && selectedSession !== undefined) countUsage("network.switch"); },
    onState: (state) => {
      const wasLive = connectionStates.get(machine.id)?.phase === "live";
      if (state.phase === "live" && !wasLive && lastLiveAt.has(machine.id) && machine.id === selectedMachineId) countUsage("connection.recovered");
      connectionStates.set(machine.id, state);
      if (state.phase === "live" && !wasLive) void themes.sync(machine.id);
      if (state.phase === "live") refreshEpicSessions(machine.id);
      if (state.authFailure) {
        for (const view of conversationViews.values()) view.refreshWorking();
      }
      if (state.phase === "live" && !wasLive) void flushUsage();
      launchSheet?.refresh();
      if (state.phase === "live") lastLiveAt.set(machine.id, Date.now());
      if (state.phase === "live" && !wasLive) {
        clearTransientAttachmentNotes(document, machine.id);
        forgetFileTickets();
        retryAttachmentPreviews(document, machine.id);
        retryReplyMedia();
      }
      else restateAttachmentNotes(document, machine.id);
      const connectedNotice = firstConnections.observe(machine.id, machine.label, state);
      if (connectedNotice) toast(connectedNotice);
      if (state.phase === "failed" || state.phase === "backoff") invalidateMachineLeases(machine.id);
      if (state.phase === "failed" && state.authFailure) settleSendsForPairingLoss(machine);
      if (messageStatus?.held && messageStatus.session?.startsWith(`${machine.id}:`) && selectedMachineId === machine.id && selectedSession) settleHeldComposerStatus(machine.id, selectedSession);
      if (state.authFailure === "revoked") purgeMachineConversations(machine.id, { forgetInMemory: false });
      if (state.authFailure) {
        window.clearTimeout(catalogExpiryTimers.get(machine.id));
        catalogExpiryTimers.delete(machine.id);
        catalogExpiresAt.delete(machine.id);
        resolveAttention(`${machine.id}:hub_disconnected`);
        for (const key of [...controlLostToOutage]) if (key.startsWith(`${machine.id}:`)) controlLostToOutage.delete(key);
        void addAttention(machine, undefined, "auth_loss", {
          headline: "Machine needs pairing",
          detail: state.reason ?? pairingLostBanner(machine.label),
          severity: "critical",
          action: "repair",
          fingerprint: `${machine.id}:auth_loss`,
        });
      }
      if (state.phase === "live") {
        resolveAttention(`${machine.id}:hub_disconnected`);
        resolveAttention(`${machine.id}:auth_loss`);
      }
      if (state.phase === "failed" && state.fatal === true && !state.authFailure) {
        for (const item of attention) {
          if (item.machineId === machine.id && item.kind === "session_transport" && item.fingerprint) resolveAttention(item.fingerprint);
        }
        void addAttention(machine, undefined, "hub_disconnected", {
          headline: `Lost connection to ${machine.label}`,
          detail: fatalConnectionRecovery(state.reason),
          severity: "warning",
          action: "none",
          payload: { reason: state.reason, stage: state.stage },
          fingerprint: `${machine.id}:hub_disconnected`,
        });
      }
      render();
      if (machine.id === selectedMachineId && wasLive !== (state.phase === "live")) slashCommands?.palette.sync();
    },
    onAttachState: (session, state) => {
      const key = sessionKey(machine.id, session);
      if (state.phase !== "live") liveSendApprovals.delete(key);
      const attachWasLive = attachStates.get(key)?.phase === "live";
      attachStates.set(key, state);
      if (state.phase === "live") queueMicrotask(() => runPendingCardCommand(machine.id, session));
      else if ((state.phase === "failed" || state.phase === "backoff") && pendingCardCommand?.machineId === machine.id && pendingCardCommand.session === session) {
        const label = pendingCardCommand.command === "finish" ? "Finish" : "Reload Cassy";
        pendingCardCommand = undefined; toast(`${label} was not sent. Try again once connected.`, { failure: true }); renderConversationList();
      }
      if (attachWasLive && state.phase !== "live") workPicture.disconnected(machine.id, session);
      if (state.phase === "live" && !attachWasLive) { workPicture.disconnected(machine.id, session); workPicture.reattached(machine.id, session); }
      if (state.phase === "live") {
        sessionsEverLive.add(key);
        clearTransportStatus(key);
        void restorePaneControlThenFlush(machine, session);
        if (!attachWasLive) {
          clearTransientAttachmentNotes(document, machine.id);
          forgetFileTickets();
          retryAttachmentPreviews(document, machine.id);
          retryReplyMedia();
        }
        resolveAttention(`${machine.id}:${session}:session_transport`);
        const recovered = attention.filter((item) => !item.acknowledgedAt
          && item.machineId === machine.id && item.session === session
          && (item.kind === "daemon_disconnected" || item.kind === "session_removed"));
        if (recovered.length) void acknowledgeAttentionGroup(recovered);
      }
      else restateAttachmentNotes(document, machine.id);
      if (selectedMachineId === machine.id && selectedSession === session) {
        render();
        if (attachWasLive !== (state.phase === "live")) slashCommands?.palette.sync();
      }
      else renderConversationList();
    },
    onAuthFailure: (kind, detail) => {
      if (kind === "expired") return;
      pairingStatus = `${detail}. Re-pair in Cassy Cloud; no browser reset is required.`;
      render();
    },
    onCredentialRefreshed: async (refreshed) => {
      await catalog.put(refreshed);
      const accepted = (await catalog.snapshot()).machines.find((m) => m.id === refreshed.id);
      if (accepted) {
        Object.assign(refreshed, accepted); machines.set(refreshed.id, refreshed);
        for (const record of await installationStore.list()) {
          if (!record.pending && record.id === `${accepted.id}@${new URL(accepted.baseUrl).origin}` && accepted.credentialGeneration !== undefined) {
            record.known = { deviceId: accepted.deviceId, credentialGeneration: accepted.credentialGeneration };
            await installationStore.put(record);
          }
        }
      }
    },
    onHubBuild: (build) => { if (new URL(machine.baseUrl).origin === location.origin) reloadForHubBuild?.observe(build); },
    onMachineInfo: (info) => {
      if (!reloadForHubBuild?.pending()) releaseFirework.observe(machine.id, info?.version);
      machineInfo.set(machine.id, info);
      render();
    },
    onSessions: (listed, freshnessThresholdSecs, stopped) => {
      const previous = new Map((sessions.get(machine.id) ?? []).map(item => [item.name, item]));
      const ttl = freshnessThresholdSecs !== undefined && Number.isFinite(freshnessThresholdSecs) && freshnessThresholdSecs > 0 ? freshnessThresholdSecs * 1000 : Infinity;
      workerHosts.set(machine.id, listed.filter(item => item.worker_host && item.liveness === "live" && !item.ended));
      const items = reconcileCatalog([...previous.values()], listed, stopped, Date.now() - ttl);
      fleetCatalogUpdatedAt.set(machine.id, new Date().toISOString());
      cachedCatalogs.delete(machine.id);
      if (!conversationPersistenceBlocked.has(machine.id)) catalogCache.save(machine.id, items);
      readmitCredential(machines.get(machine.id) ?? machine);
      catalogExpiresAt.set(machine.id, Date.now() + ttl);
      window.clearTimeout(catalogExpiryTimers.get(machine.id));
      if (Number.isFinite(ttl)) catalogExpiryTimers.set(machine.id, window.setTimeout(() => render(), ttl));
      for (const item of items) {
        if (sessionStopped(item)) supervisorCommands.get(sessionKey(machine.id, item.name))?.ended(item.ended?.reason ?? "daemon_stopped");
      }
      retireEndedSessionNotices(machine.id, items);
      const replaced = new Set(items.filter(item => {
        const before = previous.get(item.name);
        return before && (before.database_id ?? before.name) !== (item.database_id ?? item.name);
      }).map(item => item.name));
      rememberComposerDraft();
      sessions.set(machine.id, items);
      for (const item of items) observeNotification(machine.id, item.database_id ?? item.name, item.notification_head ?? 0);
      settleSendsForStoppedSessions(machine, items, replaced);
      for (const name of replaced) {
        clearConversation(sessionKey(machine.id, name));
        connections.get(machine.id)?.requestConversationHistory(name);
      }
      if (replaced.size || items.some(item => !previous.has(item.name))) {
        syncJournal(machine);
        if (operatorInbox) void restoreOperatorInbox();
      }
      refreshCardStatuses(machine.id, items);
      const project = epicSessions().filter(entry => entry.machineId === machine.id).map(entry => entry.session.name);
      for (const item of items) {
        const before = previous.get(item.name);
        if (project.includes(item.name) && sessionReachable(item) && (!before || !sessionReachable(before) || before.started_at !== item.started_at)) {
          void loadStatus(machine.id, item.name);
        }
      }
      const stoppedSelection = selectedMachineId === machine.id && selectedSession !== undefined
        && !items.some(item => item.name === selectedSession && sessionRunning(item));
      if (stoppedSelection) commitSelection({ machineId: machine.id });
      if (!openPairedSession(machine.id, visibleSessions(machine.id))) restoreLastSession(machine.id, visibleSessions(machine.id));
      attachPreviewedSession(machine.id);
      attachIncomingConversationPreviews(machine.id, items);
      updateConversationViews();
      render(true, stoppedSelection);
      if (stoppedSelection && !document.querySelector("dialog[open]")) document.querySelector<HTMLElement>("#conversation-search")?.focus();
    },
    onMachineEvent: (event, replaying) => {
      const kind = String(event.kind ?? "hub_event");
      if (kind === "theme_changed") void themes.sync(machine.id, event.payload);
      if (kind === "show_fired" && !replaying) void loadFireworks().then(shows => shows.announced(event.payload)).catch(() => {  });
      if ((["daemon_disconnected", "daemon_error", "pane_exited", "session_removed"].includes(kind) || event.enrichment !== undefined)
        && machineEventRaisesAttention(kind, event.payload ?? event.diagnostic)) {
        void upsertMachineEventAttention(machine, event);
      }
      if (typeof event.session === "string" && epicSessions().some(item => item.machineId === machine.id && item.session.name === event.session)) {
        void loadStatus(machine.id, event.session);
      }
      if (selectedMachineId === machine.id && selectedSession &&
          (typeof event.session !== "string" || event.session === selectedSession)) {
        if (typeof event.session !== "string") refreshEpicSessions(machine.id);
        void loadLease(machine.id, selectedSession);
      }
    },
    onSessionState: (session, state, scrollback) => {
      void renderSessionState(machine.id, session, state, scrollback);
    },
    onScrollbackPage: (session, page) => acceptRawOutputPage(machine.id, session, page),
    onFlowControlReset: (session) => refreshRawOutput(machine.id, session),
    onOutput: (session, pane, data) => {
      const key = paneKey(machine.id, session, pane);
      paneLastActivity.set(key, Date.now());
      refreshWorkingLines();
      if (!connections.get(machine.id)?.paneBootstrap(session, pane)) paneOutput.set(key, appendOutputTail(paneOutput.get(key), data));
      if (rawOutput?.key === key) refreshRawOutput(machine.id, session);
    },
    onMessageQueued: (session, receipt, frameFence) => {
      const accepted = machines.get(machine.id);
      if (frameFence && (!accepted || accepted.deviceId !== machine.deviceId || accepted.baseUrl !== machine.baseUrl || accepted.credentialId !== frameFence.credentialId || credentialFence(accepted).generation !== frameFence.generation)) return;
      const scope = deliveryScope(machine, session);
      if (!admitNotification(machine, scope.database_id, receipt.notification_id)) return;
      conversationHistory(sessionKey(machine.id, session)).acknowledge(receipt);
      if (accepted) journalWrites = journalWrites.then(async () => {
        await sendJournal.acknowledge(scope, receipt, credentialFence(accepted));
      }).catch(() => {  });
      if (messageDelivery?.session === sessionKey(machine.id, session) && messageDelivery.clientRef === receipt.client_ref) { messageDelivery = undefined; document.querySelector<HTMLElement>("#message-delivery")?.setAttribute("hidden", ""); }
      settleHeldComposerStatus(machine.id, session);
      updateConversationViews(); renderConversationList();
    },
    onOperatorMessage: (session, message) => {
      if (!admitNotification(machine, deliveryScope(machine, session).database_id, message.notification_id)) return;
      conversationHistory(sessionKey(machine.id, session), session).hydrateSend(message);
      updateConversationViews(); renderConversationList();
      if (selectedMachineId === machine.id && selectedSession === session) render();
    },
    onMessageRejected: async (session, clientRef, detail, rejection) => {
      if (supervisorCommandSession(machine.id, session).reject(clientRef, detail, rejection?.retryable === true)) return;
      const key = sessionKey(machine.id, session);
      const scope = deliveryScope(machine, session);
      const settled = await sendJournal.refuse(scope, clientRef, credentialFence(machine), detail, rejection?.retryable === true);
      if (!currentScope(machine, scope) || settled === "stale") return;
      if (settled === "held" && reholdRefusedSend(machine, session, clientRef)) {
        if (messageDelivery?.session === key && messageDelivery.clientRef === clientRef) {
          messageDelivery = undefined;
          document.querySelector<HTMLElement>("#message-delivery")?.setAttribute("hidden", "");
        }
        if (selectedMachineId === machine.id && selectedSession === session && heldSends.get(key)?.some((held) => held.clientRef === clientRef)) {
          showHeldSendStatus(machine.id, session);
        }
        updateConversationViews(); renderConversationList();
        return;
      }
      if (refusal(detail).action === "take-control") controlTakenAfterRefusal.delete(key);
      const onBubble = conversationHistory(key).reject(clientRef, detail);
      const trackedDelivery = messageDelivery?.session === key && messageDelivery.clientRef === clientRef;
      if (trackedDelivery) {
        messageDelivery = undefined;
        document.querySelector<HTMLElement>("#message-delivery")?.setAttribute("hidden", "");
      }
      if (selectedMachineId === machine.id && selectedSession === session && (onBubble || trackedDelivery)) {
        showComposerStatus(onBubble ? REFUSED_SEE_ABOVE : refusalSentence(detail), "error");
      }
      updateConversationViews(); renderConversationList();
    },
    onSupervisorCommandSupport: (session, supported, entries) => {
      const commands = supervisorCommandSession(machine.id, session);
      const changed = JSON.stringify(commands.entries) !== JSON.stringify(entries);
      commands.supported = supported; commands.entries = entries;
      slashCommands?.palette.sync();
      if (changed && selectedMachineId === machine.id && selectedSession === session) render();
    },
    onSupervisorCommandReceipt: (session, receipt) => {
      const commands = supervisorCommandSession(machine.id, session);
      const requested = commands.receipts.get(receipt.client_ref)?.command;
      commands.receive(receipt);
      if ((requested === "mcp" || requested === "standby") && receipt.command === requested && receipt.phase === "observed") void connections.get(machine.id)?.refreshSessions();
    },
    onOperatorReply: (session, reply, frameFence) => {
      if (!admitNotification(machine, deliveryScope(machine, session).database_id, reply.notification_id)) return;
      if (isOperatorNotice(reply)) { void applyOperatorNotice(machine, session, reply, frameFence); return; }
      void persistDeviceReply(machine, session, reply, frameFence);
      conversationHistory(sessionKey(machine.id, session), session).receive({ ...reply, device_persisted: false }, Date.now(), session);
      scheduleReceiptCheck(sessionKey(machine.id, session));
      scheduleReplyPresentation();
    },
    onConversationHistoryRequested: (session, before, requestId) => {
      const cursor = conversationHistoryPage(sessionKey(machine.id, session));
      cursor.request(requestId, before);
      updateConversationViews();
    },
    onConversationHistoryFailed: (session, detail, before, requestId) => {
      const cursor = conversationHistoryPage(sessionKey(machine.id, session));
      cursor.fail(requestId, detail, before);
      updateConversationViews();
    },
    onConversationHistoryUnavailable: (session) => {
      const cursor = conversationHistoryPage(sessionKey(machine.id, session));
      if (cursor.loaded || cursor.unavailable) return;
      cursor.unavailable = true;
      updateConversationViews();
    },
    onOperatorNoticeResolved: (session, resolved) => {
      resolveAttention(noticeFingerprint(machine.id, session, resolved.notification_id, resolved.subject));
    },
    onConversationHistory: (session, page: ConversationHistoryPage, frameFence) => {
      const key = sessionKey(machine.id, session);
      const cursor = conversationHistoryPage(key);
      if (cursor.receive(page)) countUsage("history.older");
      const history = conversationHistory(key, session);
      const { database_id } = deliveryScope(machine, session);
      const allowed = (row: { notification_id: number }) => admitNotification(machine, database_id, row.notification_id);
      if (page.open_attention !== undefined) {
        const through = Math.max(0, ...page.messages.map(row => row.notification_id), ...page.replies.map(row => row.notification_id), ...page.open_attention.map(row => row.notification_id));
        history.setOpenAttention(page.open_attention.filter(allowed).map(reply => ({ ...reply, device_persisted: false })), through);
      }
      for (const message of [...page.messages, ...(page.earlier_messages ?? [])]) if (allowed(message)) history.hydrateSend(message);
      for (const reply of [...page.replies, ...(page.open_attention ?? []), ...(page.earlier_replies ?? [])]) {
        if (!allowed(reply)) continue;
        if (isOperatorNotice(reply)) {
          if (reply.session === undefined || reply.session === session) void applyOperatorNotice(machine, session, reply, frameFence);
          continue;
        }
        if (reply.session === undefined || reply.session === session) void persistDeviceReply(machine, session, reply, frameFence);
        history.hydrateReply(reply.session === undefined || reply.session === session ? { ...reply, device_persisted: false } : reply);
      }
      scheduleReplyPresentation();
      workPicture.coverHistory(machine.id, session, history.visibleEvents()[0]?.at);
      if (selectedMachineId === machine.id && selectedSession === session) render();
    },
    onSessionSummary: (session, summary) => {
      sessionSummaries.set(sessionKey(machine.id, session), summary);
      render();
    },
    onWorkEvents: (session, page) => {
      workPicture.page(machine.id, session, page);
      workPicture.coverHistory(machine.id, session, conversationHistory(sessionKey(machine.id, session), session).visibleEvents()[0]?.at);
    },
    onWorkEventDetail: (session, detail) => workPicture.detail(machine.id, session, detail),
    onWorkEventsFailed: (session, requestId, detail) => workPicture.failed(machine.id, session, requestId, detail),
    onWorkEventsAppended: (session) => workPicture.appended(machine.id, session),
    onSocketError: (session, detail) => {
      renderTerminalFailure(machine.id, session, detail);
      if (!transportFailureNeedsAttention(attachStates.get(sessionKey(machine.id, session)), connectionStates.get(machine.id))) return;
      void addAttention(machine, session, "session_transport", { headline: `Lost connection to ${machine.label}`, detail: `Not retrying: ${detail}`, severity: "critical", action: "none", payload: detail, fingerprint: `${machine.id}:${session}:session_transport` });
    },
  });
}

function attentionEnrichment(value: unknown): AttentionEnrichment | undefined {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined;
  const candidate = value as Record<string, unknown>;
  if (!["critical", "warning", "info"].includes(String(candidate.severity))) return undefined;
  if (!["repair", "view_pane", "retry", "open_pr", "none"].includes(String(candidate.action))) return undefined;
  if (typeof candidate.summary !== "string" || typeof candidate.fingerprint !== "string") return undefined;
  if (candidate.detail !== undefined && candidate.detail !== null && typeof candidate.detail !== "string") return undefined;
  return candidate as unknown as AttentionEnrichment;
}

async function upsertMachineEventAttention(machine: StoredMachine, event: Record<string, unknown>): Promise<void> {
  const kind = String(event.kind ?? "hub_event");
  const session = typeof event.session === "string" ? event.session : undefined;
  const sequence = typeof event.sequence === "number" || typeof event.sequence === "string"
    ? String(event.sequence)
    : crypto.randomUUID();
  const id = `${machine.id}:event:${sequence}`;
  const existing = attention.find((item) => item.id === id);
  const payload = event.payload ?? event.diagnostic ?? event;
  const pending = event.enrichment_pending === true;
  const provisional = existing ?? createAttentionItem({
    id,
    machineId: machine.id,
    machineLabel: machine.label,
    session,
    kind,
    createdAt: typeof event.at === "string" ? event.at : new Date().toISOString(),
  }, machineEventAttention(kind, payload, pending));
  const enriched = attentionEnrichment(event.enrichment);
  const next = enriched
    ? applyAttentionEnrichment(provisional, enriched, typeof event.enriched_at === "string" ? event.enriched_at : undefined)
    : { ...provisional, enrichmentPending: pending };
  const wasCritical = existing?.severity === "critical";
  if (existing && existing.severity !== next.severity) reclassifiedAttentionIds.add(id);
  if (!wasCritical && next.severity === "critical") newCriticalAttentionIds.add(id);
  attention = existing
    ? attention.map((item) => item.id === id ? next : item)
    : [next, ...attention];
  await attentionStore.put(next);
  render();
  newCriticalAttentionIds.delete(id);
  reclassifiedAttentionIds.delete(id);
}

function restoreLastSession(machineId: string, items: readonly HubSession[]): void {
  if (selectedSession !== undefined) return;
  const session = restorableSession(restoreTarget, machineId, items);
  if (!session) return;
  restoreTarget = undefined;
  void openSession(machineId, session);
}

function openPairedSession(machineId: string, items: readonly HubSession[]): boolean {
  if (openAfterPairing !== machineId) return false;
  openAfterPairing = undefined;
  const session = pairedSessionToOpen(items);
  if (!session || selectedMachineId !== machineId || selectedSession !== undefined) return false;
  void openSession(machineId, session);
  return true;
}

function launchAvailability(): "ready" | "grant" | undefined {
  if (!machines.size) return undefined;
  return [...machines.values()].some(canLaunch) ? "ready" : "grant";
}

function launchConnection(machineId: string): HubConnectionSupervisor {
  const machine = machines.get(machineId);
  if (!machine) throw new Error("That machine is no longer paired with this browser.");
  return ensureConnection(machine);
}

let launchSheet: LaunchSheet | undefined;
let launchSheetLoading = false;
function openLaunchSheet(): void {
  if (launchSheet) { launchSheet.open(); return; }
  if (launchSheetLoading) return;
  launchSheetLoading = true;
  void import("./launch-session").then(({ LaunchSheet }) => {
    launchSheet = new LaunchSheet({
      machines: () => [...machines.values()].map((machine) => ({
        id: machine.id, label: machine.label, scopes: machine.scopes, defaultCli: machineInfo.get(machine.id)?.default_supervisor_cli,
        connection: fleetConnectionLabel(connectionStates.get(machine.id), machine.id),
        launchDropped: launchDroppedMachines.has(machine.id),
      })),
      currentMachineId: () => selectedMachineId,
      projects: (machineId, signal) => launchConnection(machineId).projects(signal),
      profiles: (machineId, signal, target, profile) => launchConnection(machineId).launchProfiles(signal, target, profile),
      browse: (machineId, root, path, signal) => launchConnection(machineId).browseProjects(root, path, signal),
      launch: (machineId, request) => launchConnection(machineId).launchSession(request),
      reportLaunchTiming: (machineId, timing) => { void Promise.resolve().then(() => launchConnection(machineId).postLaunchTiming(timing)).catch(() => {}); },
      grant: async (machineId) => {
        await launchConnection(machineId).enableSessionLaunch();
        settleLaunchDropped(machineId);
      },
      sessionListed: async (machineId, session) => {
        if ((await launchConnection(machineId).refreshSessions()).some((item) => item.name === session)) return true;
        const ended = sessions.get(machineId)?.find((item) => item.name === session)?.ended;
        return ended ? { ended: ended.reason } : false;
      },
      open: (machineId, session) => {
        focusJumpedComposer(openSession(machineId, session));
      },
      openAccounts: () => openAccounts(),
      openPairing: (machineId) => openRepairDialog(machineId),
    });
    launchSheet.open();
  }).catch(() => {
    toast("Could not open New session. Try again or reload Commander.", { failure: true });
  }).finally(() => { launchSheetLoading = false; });
}

let accountsSheet: Promise<import("./accounts-panel").AccountsSheet> | undefined;
function openAccounts(): void {
  accountsSheet ??= import("./accounts-panel").then(({ AccountsSheet }) => new AccountsSheet({
    machines: () => [...machines.values()].map(machine => ({ id: machine.id, label: machine.label, scopes: machine.scopes })),
    checkUsage: (machineId, account, signal) => launchConnection(machineId).checkAccountUsage(account, signal),
    list: (machineId, signal) => launchConnection(machineId).accounts(signal),
    gateway: (machineId, signal) => launchConnection(machineId).gatewayAccounts(signal),
    change: (machineId, change) => launchConnection(machineId).changeAccount(change),
    changed: machineId => launchSheet?.accountsChanged(machineId),
    copy: text => navigator.clipboard.writeText(text),
  }));
  void accountsSheet.then(sheet => sheet.open()).catch(() => {
    accountsSheet = undefined;
    toast("Could not open Accounts. Try again or reload Commander.", { failure: true });
  });
}

let guideSheet: Promise<import("./guide-panel").GuideSheet> | undefined;
function openGuide(): void {
  guideSheet ??= import("./guide-panel").then(({ GuideSheet }) => new GuideSheet({
    machines: () => [...machines.values()].map(machine => ({ id: machine.id, label: machine.label, scopes: machine.scopes })),
    list: (machineId, scope, signal) => launchConnection(machineId).guideProjects(scope, signal),
    project: (machineId, key, signal) => launchConnection(machineId).guideProject(key, signal),
    onboard: (machineId, body, signal) => launchConnection(machineId).onboardGuideProject(body, signal),
    save: (machineId, body) => launchConnection(machineId).saveGuideProject(body),
    allowEditing: machineId => launchConnection(machineId).enableFactoryOperate(),
    copy: text => navigator.clipboard.writeText(text),
  }));
  void guideSheet.then(sheet => { sheet.open(); countUsage("directory.open"); }).catch(() => {
    guideSheet = undefined;
    toast("Could not open the project directory. Try again or reload Commander.", { failure: true });
  });
}

let broadcastSheet: Promise<import("./broadcast-panel").BroadcastSheet> | undefined;
function openBroadcast(): void {
  broadcastSheet ??= import("./broadcast-panel").then(({ BroadcastSheet }) => new BroadcastSheet({
    machines: () => [...machines.values()].map(({ id, label, scopes }) => ({ id, label, scopes })),
    preview: (machineId, signal) => launchConnection(machineId).previewBroadcast(signal),
    send: (machineId, request) => launchConnection(machineId).sendBroadcast(request),
    confirmed: () => countUsage("broadcast.send"),
  }));
  void broadcastSheet.then(sheet => sheet.open()).catch(() => {
    broadcastSheet = undefined;
    toast("Could not open the broadcast. Try again or reload Commander.", { failure: true });
  });
}

let appearanceSheet: Promise<import("./appearance-panel").AppearanceSheet> | undefined;
function openAppearance(): void {
  appearanceSheet ??= import("./appearance-panel").then(({ AppearanceSheet }) => new AppearanceSheet(themes));
  void appearanceSheet.then(sheet => sheet.open()).catch(() => {
    appearanceSheet = undefined;
    toast("Could not open Appearance. Try again or reload Commander.", { failure: true });
  });
}

const pairingCards = new Map<string, Omit<PairingCard, "expired">>();
function repaintPairing(threadKey: string): void {
  for (const [viewKey, view] of conversationViews) if (viewKey === threadKey || viewKey.startsWith(`${threadKey}:`)) view.update();
}
function canCreatePairingLink(machineId: string | undefined): boolean {
  return Boolean(machineId && machines.get(machineId)?.scopes.includes("pane-input") && hubSupports(machineId, OPERATOR_PAIRING_CAPABILITY));
}
function createPairingLink(machineId: string, session: string): void {
  const machine = machines.get(machineId);
  const threadKey = sessionKey(machineId, session);
  if (!machine) return;
  openPairingDialog(document, {
    machine: machine.label,
    origin: location.origin,
    create: async (origin) => {
      const outcome = await requestOperatorPairing(origin, machine.label, (body) => launchConnection(machineId).operatorPairing(body));
      if ("error" in outcome) return outcome.error;
      countUsage("pairing.create");
      pairingCards.set(threadKey, outcome.card);
      repaintPairing(threadKey);
      window.setTimeout(() => repaintPairing(threadKey), Math.max(0, outcome.card.expiresAt - Date.now()) + 250);
      requestAnimationFrame(() => document.querySelector<HTMLElement>("[data-testid='pairing-card'] button")?.focus({ preventScroll: false }));
      return undefined;
    },
  });
}

let qualitySheet: Promise<import("./quality-panel").QualitySheet> | undefined;
function openQuality(): void {
  const machineId = selectedMachineId, session = selectedSession;
  if (!machineId || !session) return;
  qualitySheet ??= import("./quality-panel").then(({ QualitySheet }) => new QualitySheet({
    load: () => launchConnection(qualityTarget!.machineId).quality(qualityTarget!.session),
  }));
  qualityTarget = { machineId, session };
  void qualitySheet.then(sheet => sheet.open(conversationLabel(machineId, session))).catch(() => {
    qualitySheet = undefined;
    toast("Could not open Quality. Try again or reload Commander.", { failure: true });
  });
}
let qualityTarget: { machineId: string; session: string } | undefined;

function ensureConnection(machine: StoredMachine): HubConnectionSupervisor {
  return ensureMachineConnection(machine, connections, createConnection);
}

async function addAttention(machine: StoredMachine, session: string | undefined, kind: string, content: string | AttentionContent, at?: string): Promise<void> {
  const createdAt = at ?? new Date().toISOString();
  const item = createAttentionItem({
    id: `${machine.id}:${session ?? "machine"}:${kind}:${createdAt}:${crypto.randomUUID()}`,
    machineId: machine.id,
    machineLabel: machine.label,
    session,
    kind,
    createdAt,
  }, content);
  const merge = mergeAttentionItem(attention, item);
  if (merge.stored.severity === "critical" && !merge.repeat) newCriticalAttentionIds.add(merge.stored.id);
  attention = merge.items;
  await attentionStore.put(merge.stored);
  render();
  newCriticalAttentionIds.delete(merge.stored.id);
}

const noticePersistence = new NoticePersistence();
function applyOperatorNotice(machine: StoredMachine, session: string, reply: OperatorReply & { at?: string; session?: string }, frameFence?: CredentialFence): Promise<void> {
  if (reply.session !== undefined && reply.session !== session) return Promise.resolve();
  const fence = frameFence ?? credentialFence(machine);
  const scope = deliveryScope(machine, session);
  const current = async () => {
    const installed = (await catalog.snapshot()).machines.find(item => item.id === machine.id && item.deviceId === machine.deviceId && item.baseUrl === machine.baseUrl);
    return Boolean(currentScope(machine, scope) && installed && installed.credentialId === fence.credentialId && credentialFence(installed).generation === fence.generation && !conversationPersistenceBlocked.has(machine.id));
  };
  return noticePersistence.keep(scopeKey(scope), reply, async () => {
    const plan = planNotice(machine.id, session, reply, (fingerprint) => attention.some((item) => item.fingerprint === fingerprint));
    if (plan.action === "raise") await addAttention(machine, session, NOTICE_KIND, plan.content, noticeTime(reply.at));
    else if (plan.action === "resolve") {
      let matching = attention.filter(item => item.fingerprint === plan.fingerprint);
      countAttentionDelivery(matching);
      if (!matching.length) {
        const raised = planNotice(machine.id, session, { ...reply, notice: { ...reply.notice!, resolved: false } }, () => false);
        if (raised.action !== "raise") return;
        const item = createAttentionItem({ id: `${plan.fingerprint}:${reply.notification_id}`, machineId: machine.id, machineLabel: machine.label, session, kind: NOTICE_KIND, createdAt: noticeTime(reply.at) ?? new Date().toISOString() }, raised.content);
        attention = [item, ...attention];
        matching = [item];
      }
      const acknowledgedAt = new Date().toISOString();
      for (const item of matching) {
        item.acknowledgedAt ??= acknowledgedAt;
        await attentionStore.put(item);
      }
      render();
    } else await retimeNotice(plan.fingerprint, noticeTime(reply.at));
  }, current, () => {
    connections.get(machine.id)?.send(session, { OperatorNoticePersisted: { notification_id: reply.notification_id, device_id: "" } });
  });
}

async function retimeNotice(fingerprint: string, at: string | undefined): Promise<void> {
  const changed = attention.filter((item) => item.fingerprint === fingerprint && !item.acknowledgedAt && at !== undefined && at < item.createdAt);
  if (at !== undefined) attention = attention.map((item) => changed.includes(item) ? { ...item, createdAt: at, ...(item.firstSeenAt === undefined || at < item.firstSeenAt ? { firstSeenAt: at } : {}) } : item);
  for (const item of attention.filter(candidate => candidate.fingerprint === fingerprint)) await attentionStore.put(item);
  if (changed.length) render();
}

function retireEndedSessionNotices(machineId: string, listed: readonly HubSession[]): void {
  const names = new Set(listed.map((item) => item.name));
  const open = attention.filter((item) => !item.acknowledgedAt && item.machineId === machineId && item.fingerprint?.startsWith(`notice:${machineId}:`) && item.session !== undefined && !names.has(item.session));
  if (open.length) void acknowledgeAttentionGroup(open);
}

function resolveAttention(fingerprint: string): void {
  const open = attention.filter((item) => !item.acknowledgedAt && item.fingerprint === fingerprint);
  if (open.length) void acknowledgeAttentionGroup(open);
}

function conversationConnection(machineId: string, session: string | undefined): ConnectionState | undefined {
  const machine = connectionStates.get(machineId);
  if (!session) return machine;
  const key = sessionKey(machineId, session);
  return sessionConnection(machine, attachStates.get(key), sessionsEverLive.has(key), connections.get(machineId)?.hasLiveAttach(session));
}

function machineInstalledVersion(machineId: string): string | undefined {
  return installedVersion(sessions.get(machineId) ?? [], { installed: machineInfo.get(machineId)?.installed_version });
}

async function restartHub(machineId: string): Promise<void> {
  const connection = connections.get(machineId);
  if (!connection) throw new Error("This machine is not connected.");
  await connection.restartHub();
}

function reachableMachineState(machineId: string): ConnectionState | undefined {
  const footer = machineFooterConnection(machineId);
  return footer?.phase === "live" ? footer : connectionStates.get(machineId);
}

function machineFooterConnection(machineId: string): ConnectionState | undefined {
  const prefix = `${machineId}:`;
  const listed = new Set((sessions.get(machineId) ?? []).map(session => session.name));
  const attached = [...attachStates].filter(([key, attach]) => key.startsWith(prefix) && listed.has(attach.session)).map(([key, attach]) => ({ attach, wasLive: sessionsEverLive.has(key), responding: connections.get(machineId)?.hasLiveAttach(attach.session) }));
  return machineConnection(connectionStates.get(machineId), attached);
}

function artifactMachineReach(machineId: string): ArtifactMachineReach {
  const state = machineFooterConnection(machineId);
  if (state?.phase === "live") return "live";
  const label = machineConnectionLabel(state, lastLiveAt.has(machineId));
  return label === "Reconnecting" ? "reconnecting" : "unreachable";
}

const launchDroppedStorage = (() => { try { return window.localStorage; } catch { return undefined; } })();
const launchDroppedMachines = loadLaunchDropped(launchDroppedStorage);

function announceLaunchDropped(machine: StoredMachine): void {
  launchDroppedMachines.add(machine.id);
  saveLaunchDropped(launchDroppedStorage, launchDroppedMachines);
  const notice = launchDroppedNotice(machine.label);
  void addAttention(machine, undefined, "launch_dropped", { ...notice, severity: "warning", action: "none", fingerprint: `${machine.id}:launch_dropped` });
}

function settleLaunchDropped(machineId: string): void {
  const dropped = launchDroppedMachines.delete(machineId);
  if (dropped) saveLaunchDropped(launchDroppedStorage, launchDroppedMachines);
  if (!dropped && !attention.some((item) => item.fingerprint === `${machineId}:launch_dropped`)) return;
  resolveAttention(`${machineId}:launch_dropped`);
  launchSheet?.refresh();
}

async function acknowledgeAttentionGroup(items: AttentionItem[]): Promise<void> {
  const acknowledgedAt = new Date().toISOString();
  const pending = items.filter((item) => !item.acknowledgedAt);
  countAttentionDelivery(pending);
  for (const item of pending) item.acknowledgedAt = acknowledgedAt;
  await Promise.all(pending.map((item) => attentionStore.put(item)));
  render();
}

async function pairMachine(form: HTMLFormElement): Promise<StoredMachine | false> {
  const invitation = pendingPairing?.kind === "invitation" ? pendingPairing : null;
  if (!invitation) throw new Error("Create a pairing request or open a one-time pairing link first.");
  const browserName = form.querySelector<HTMLInputElement>('input[name="device"]');
  if (browserName) browserName.value = browserName.value.trim();
  const values = new FormData(form);
  pairingDraft = updatePairingDraft(pairingDraft, values.entries(), !invitation.hubUrl);
  const operation = pairingOperations.begin();
  pairingExchangeInFlight = true;
  exchangeOperationGeneration = operation.generation;
  pairingStatus = "Updating this browser installation… Cancel restores its previous access.";
  render();
  document.querySelector<HTMLButtonElement>("#pair-dialog #pair-cancel")?.focus({ preventScroll: true });
  let machine: StoredMachine;
  try {
    machine = await installationAccess.pair({
      invitation,
      controllerOrigin: location.origin,
      legacyHubUrl: invitation.hubUrl ? undefined : String(values.get("url")),
      machineLabel: String(values.get("label")),
      rotateKey: values.get("rotate-key") === "on",
      deviceLabel: String(values.get("device")),
      operatorLabel: String(values.get("operator")),
      requestedScopes: (() => {
        const chosen = values.getAll("scope") as Scope[];
        if (form.querySelector(".pair-scope-list")) return chosen;
        if (!invitation.scopes) return undefined;
        return [...invitation.scopes.filter((scope) => scope !== "hub-admin"), ...(chosen.includes("hub-admin") ? ["hub-admin" as Scope] : [])];
      })(),
      fetcher: window.fetch.bind(window),
      createKey: createDeviceKey,
      installationGeneration: operation.generation,
      stagePersisted: (candidate, identity) => catalog.stage(candidate, identity, operation.signal),
      activatePersisted: (identity, signal) => catalog.activate(identity, signal),
      rollbackPersisted: (identity) => catalog.rollback(identity),
      acknowledge: relayOrigin ? (relay, signal) => acknowledgePairing(window.fetch.bind(window), relayOrigin, relay, signal) : undefined,
      signal: operation.signal,
      isCurrent: () => pairingOperations.isCurrent(operation),
    });
  } catch (error) {
    if (error instanceof PairingCleanupError) {
      const update = pairingCleanupFailureUpdate({
        coordinator: pairingOperations,
        operation,
        expectedPending: invitation,
        current: { pendingPairing, pairingDraft, exchangeInFlight: pairingExchangeInFlight, status: pairingStatus },
        cleanupMessage: error.message,
        resetDraft: () => createPairingDraft(location.origin),
      });
      if (!update) {
        if (pairingCancellations.ownsOperation(operation.generation)) {
          const cleared = pendingPairingStore.clear();
          pairingCleanupContext = { cause: "cancel", storeOpen: !cleared.failClosed, rollbackPending: true };
          pairingCleanupFailed = true;
          pairingStatus = cleared.failClosed
            ? LATE_ROLLBACK_FAILURE_MESSAGE
            : `${LATE_ROLLBACK_FAILURE_MESSAGE} Browser storage also refused to record the cancellation.`;
          render(false);
          openPairDialog();
        }
        return false;
      }
      const cleared = pendingPairingStore.clear();
      pendingPairing = update.pendingPairing;
      pairingDraft = update.pairingDraft;
      pairingExchangeInFlight = update.exchangeInFlight;
      pairingStatus = cleared.failClosed
        ? `${update.status}${cleared.persistentRemovalFailed ? " Browser storage removal was denied; the cancelled request is durably blocked." : ""}`
        : `${update.status} Browser storage could not durably block the cancelled request.`;
      pairingCancellations.begin(operation.generation);
      pairingCleanupContext = { cause: "failure", storeOpen: !cleared.failClosed, rollbackPending: true };
      pairingCleanupFailed = true;
      render(false);
      openPairDialog();
      throw error;
    }
    if (!pairingOperations.isCurrent(operation)) {
      if (!pendingPairing && !pairingCleanupFailed && pairingCancellations.ownsOperation(operation.generation)) {
        pairingStatus = "Pairing cancelled.";
        finishCancelledPairing();
      }
      return false;
    }
    pairingExchangeInFlight = false;
    if (error instanceof PairingStorageError) {
      pairingOperations.invalidate();
      const cleared = pendingPairingStore.clear();
      pendingPairing = null;
      pairingDraft = createPairingDraft(location.origin);
      pairingStatus = pairingStorageClearFailureMessage(error.message, cleared);
      render(false);
      throw error;
    }
    if (error instanceof PairingExchangeError && error.recoverable) {
      pairingStatus = error.message;
      render(false);
      focusPairingFeedback(document.querySelector<HTMLDialogElement>("#pair-dialog"));
      throw error;
    }
    if (error instanceof PairingExchangeError) {
      pairingOperations.invalidate();
      const cleared = pendingPairingStore.clear();
      pendingPairing = null;
      pairingDraft = createPairingDraft(location.origin);
      pairingStatus = pairingStorageClearFailureMessage(error.message, cleared);
      render(false);
      focusPairingFeedback(document.querySelector<HTMLDialogElement>("#pair-dialog"));
    } else {
      render();
    }
    throw error;
  } finally {
    pairingOperations.finish(operation);
    if (exchangeOperationGeneration === operation.generation) exchangeOperationGeneration = undefined;
  }
  if (!pairingOperations.isCurrent(operation)) return false;
  pairingExchangeInFlight = false;
  pairingCancellations.supersede();
  pairingOperations.invalidate();
  pendingPairingStore.clear();
  pendingPairing = null;
  stopPairingTimers();
  pairingDraft = createPairingDraft(location.origin);
  await loadRemovals(machine.id);
  const previousScopes = machines.get(machine.id)?.scopes;
  machines.set(machine.id, machine);
  countUsage(invitation.relay ? "pair.code" : "pair.link");
  if (launchDropped(previousScopes, machine.scopes)) announceLaunchDropped(machine);
  else if (machine.scopes.includes("session-launch")) settleLaunchDropped(machine.id);
  conversationPersistenceBlocked.delete(machine.id);
  const landing = selectionAfterPairing(machine.id, previousScopes !== undefined, selectedMachineId === undefined ? undefined : { machineId: selectedMachineId, session: selectedSession });
  const returnTo = landing.session === undefined ? undefined : { machineId: landing.machineId, session: landing.session };
  commitSelection(landing);
  if (phoneLayout() && !returnTo) openAfterPairing = machine.id;
  installPairedMachine(machine, {
    announcer: firstConnections,
    notify: toast,
    startConnection: (installed) => { replaceMachineConnection(installed, connections, connectionStates, createConnection); },
  });
  render(false);
  if (returnTo?.machineId === machine.id) void attachSelectedSession(machine.id, returnTo.session);
  return machine;
}

async function startRelayPairing(email: string): Promise<boolean> {
  if (!relayOrigin) throw new PairingRelayError("relay_unavailable", "Page-initiated pairing is unavailable in this deployment.");
  if (pairingCreateInFlight) return false;
  const generation = pairingOperations.replace();
  pairingCancellations.supersede();
  pairingCleanupFailed = false;
  stopPairingTimers();
  pendingPairingStore.clear();
  pendingPairing = null;
  pairingCreateInFlight = true;
  pairingDraft.email = email;
  pairingStatus = "Creating a pairing code…";
  render();
  const operation = pairingOperations.begin(generation);
  let created: PendingRelayRequest | undefined;
  try {
    const committed = await commitPairingResult(
      pairingOperations,
      operation,
      createPairingRequest(window.fetch.bind(window), relayOrigin, location.origin, DEFAULT_PAIRING_SCOPES, email || undefined, operation.signal),
      (value) => { created = value; },
    );
    if (!committed || !created) return false;
  } catch (error) {
    if (!pairingOperations.isCurrent(operation)) return false;
    pairingCreateInFlight = false;
    throw error;
  }
  pairingCreateInFlight = false;
  pendingPairing = created;
  pendingPairingStore.save(created);
  pairingStatus = "Waiting for a machine to claim the code…";
  render();
  resumePairingPoll();
  return true;
}

function resumePairingPoll(): void {
  if (!relayOrigin || pairingPollTimer !== undefined || pendingPairing?.kind !== "relay-request") return;
  const request = pendingPairing;
  pairingPollTimer = window.setTimeout(() => void pollRelay(request), request.interval * 1000);
}

async function pollRelay(request: PendingRelayRequest): Promise<void> {
  pairingPollTimer = undefined;
  if (pendingPairing?.kind !== "relay-request" || pendingPairing.pairingRequestId !== request.pairingRequestId) return;
  const operation = pairingOperations.begin();
  try {
    if (!relayOrigin) throw new PairingRelayError("relay_unavailable", "Page-initiated pairing is unavailable in this deployment.");
    const result = await pollPairingRequest(window.fetch.bind(window), relayOrigin, request, operation.signal);
    if (!pairingOperations.isCurrent(operation) || pendingPairing?.kind !== "relay-request" || pendingPairing.pairingRequestId !== request.pairingRequestId) return;
    if (result.kind === "authorized") {
      pendingPairing = result.invitation;
      pendingPairingStore.save(result.invitation);
      pairingStatus = "Approved. Checking that this device can reach the machine…";
      render();
      const hubUrl = result.invitation.hubUrl;
      if (hubUrl) {
        try {
          await withRequestDeadline(signal => fetch(new URL("/v1/health", hubUrl), {
            method: "GET",
            mode: "no-cors",
            cache: "no-store",
            credentials: "omit",
            signal,
          }), operation.signal, 3_000);
          if (!pairingOperations.isCurrent(operation) || pendingPairing?.kind !== "invitation") return;
          pairingStatus = "Add your name, then press Pair.";
        } catch {
          if (!pairingOperations.isCurrent(operation) || pendingPairing?.kind !== "invitation") return;
          const machine = result.invitation.machineLabel ?? result.invitation.hubId;
          pairingStatus = `Approved — this browser's reachability check for ${machine} failed. Check Tailscale (VPN), browser site permissions (Local network access), and Private DNS or secure DNS, then press Pair to try this approved invitation.`;
          render();
          focusPairingFeedback(document.querySelector<HTMLDialogElement>("#pair-dialog"));
          return;
        }
        render();
      }
      return;
    }
    request.interval = result.interval;
    if (result.kind !== "slow-down") request.expiresAt = result.expiresAt;
    pendingPairingStore.save(request);
    pairingStatus = result.kind === "claimed" ? "The machine has the code. Approve the request in its terminal to finish." : result.kind === "slow-down" ? `Checking every ${result.interval} seconds.` : "Waiting for a machine to claim the code…";
    render();
    resumePairingPoll();
  } catch (error) {
    if (!pairingOperations.isCurrent(operation) || pendingPairing?.kind !== "relay-request" || pendingPairing.pairingRequestId !== request.pairingRequestId) return;
    const terminal = error instanceof PairingRelayError && ["request_mismatch", "expired_request"].includes(error.code);
    if (terminal) {
      pairingOperations.invalidate();
      pendingPairingStore.clear();
      pendingPairing = null;
    }
    pairingStatus = error instanceof PairingRelayError ? error.message : "The pairing service is unavailable. Retrying without discarding this request.";
    render();
    if (!terminal) resumePairingPoll();
  } finally {
    pairingOperations.finish(operation);
  }
}

function cancelPendingPairing(): void {
  const verifiesCleanup = pairingExchangeInFlight;
  pairingCancellations.begin(verifiesCleanup ? exchangeOperationGeneration : undefined);
  pairingOperations.invalidate();
  const cleared = pendingPairingStore.clear();
  pendingPairing = null;
  pairingCreateInFlight = false;
  pairingExchangeInFlight = false;
  pairingDraft = createPairingDraft(location.origin);
  stopPairingTimers();
  const outcome = cancellationOutcome(cleared, verifiesCleanup);
  pairingStatus = outcome.status;
  pairingCleanupFailed = outcome.cleanupFailed;
  pairingCleanupContext = { cause: "cancel", storeOpen: !cleared.failClosed, rollbackPending: false };
  if (outcome.cleanupFailed || outcome.verifying) {
    render(false);
    openPairDialog();
    return;
  }
  finishCancelledPairing();
}

function finishCancelledPairing(): void {
  pairingCleanupFailed = false;
  pairingCancellations.supersede();
  const dialog = document.querySelector<HTMLDialogElement>("#pair-dialog");
  if (dialog) closeModal(dialog);
  render(false);
  toast(pairingStatus || "Pairing cancelled.");
}

async function retryPairingCleanup(): Promise<void> {
  const ticket = pairingCancellations.beginRetry();
  if (!ticket) return;
  pairingStatus = "Retrying cleanup…";
  render(false);
  const cleared = pendingPairingStore.clear();
  let recovery: { pendingCleanup?: number; failed?: boolean };
  try {
    const remotePending = await installationAccess.recover(window.fetch.bind(window));
    recovery = { pendingCleanup: remotePending || (await catalog.recoverPending()).pendingCleanup };
  } catch {
    recovery = { failed: true };
  }
  if (!pairingCancellations.finishRetry(ticket)) return;
  const outcome = cleanupRetryOutcome(cleared, recovery);
  pairingStatus = outcome.status;
  if (outcome.done) {
    const restored = await catalog.snapshot();
    for (const machine of restored.machines) {
      if (!machines.has(machine.id)) {
        await loadRemovals(machine.id);
        machines.set(machine.id, machine);
        ensureConnection(machine);
      }
    }
    selectedMachineId ??= machines.keys().next().value;
    finishCancelledPairing();
    return;
  }
  pairingCleanupContext = {
    cause: pairingCleanupContext.cause,
    storeOpen: !cleared.failClosed,
    rollbackPending: recovery.failed === true || (recovery.pendingCleanup ?? 0) > 0,
  };
  render(false);
}

function stopPairingTimers(): void {
  if (pairingPollTimer !== undefined) window.clearTimeout(pairingPollTimer);
  if (pairingCountdownTimer !== undefined) window.clearInterval(pairingCountdownTimer);
  pairingPollTimer = undefined;
  pairingCountdownTimer = undefined;
}

let pairingCountdownShown: { request: string; ms: number } | undefined;

function pairingRequestKey(pending: PendingPairing | null): string | undefined {
  if (!pending) return undefined;
  return pending.kind === "relay-request" ? pending.pairingRequestId : pending.relay?.pairingRequestId ?? pending.token;
}

function lastPairingCountdown(): number | undefined {
  const request = pairingRequestKey(pendingPairing);
  return request !== undefined && pairingCountdownShown?.request === request ? pairingCountdownShown.ms : undefined;
}

function shownPairingCountdown(): string | undefined {
  const expiresAt = pendingPairing?.expiresAt;
  if (!expiresAt) return undefined;
  return countdownLabel(nextCountdown(expiresAt, Date.now(), lastPairingCountdown()));
}

function syncPairingCountdown(): void {
  if (pairingCountdownTimer !== undefined) window.clearInterval(pairingCountdownTimer);
  pairingCountdownTimer = undefined;
  const expiresAt = pendingPairing?.expiresAt;
  if (!expiresAt) { pairingCountdownShown = undefined; return; }
  const update = () => {
    const output = document.querySelector<HTMLElement>("#pair-countdown");
    const remaining = nextCountdown(expiresAt, Date.now(), lastPairingCountdown());
    const request = pairingRequestKey(pendingPairing);
    if (request !== undefined) pairingCountdownShown = { request, ms: remaining };
    const label = countdownLabel(remaining);
    if (output && output.textContent !== label) output.textContent = label;
    if (remaining === 0) {
      pairingOperations.invalidate();
      pendingPairingStore.clear();
      pendingPairing = null;
      pairingCreateInFlight = false;
      pairingExchangeInFlight = false;
      pairingDraft = createPairingDraft(location.origin);
      pairingStatus = "This pairing request has expired.";
      stopPairingTimers();
      render(false);
    }
  };
  update();
  pairingCountdownTimer = window.setInterval(update, 1000);
}

async function openSession(machineId: string, session: string, deferAttach = false): Promise<void> {
  if (selectedSession !== undefined && selectedMachineId !== undefined && selectedMachineId !== machineId) countUsage("machine.switch");
  commitSelection({ machineId, session });
  if (deferAttach) {
    const opened = selection;
    await new Promise<void>(resolve => window.setTimeout(resolve, 0));
    if (selection !== opened) return;
  }
  await attachSelectedSession(machineId, session);
}

async function attachSelectedSession(machineId: string, session: string): Promise<void> {
  conversationOpenedAt.set(sessionKey(machineId, session), Date.now());
  if (!statuses.has(sessionKey(machineId, session))) statusPending.add(sessionKey(machineId, session));
  render();
  if (sessions.get(machineId)?.find((item) => item.name === session)?.ended) return;
  renderTerminalConnecting(machineId, session);
  if (phoneLayout()) {
    await new Promise<void>(resolve => window.setTimeout(resolve, 0));
    if (selectedMachineId !== machineId || selectedSession !== session) return;
  }
  for (const id of machines.keys()) refreshEpicSessions(id, true);
  await Promise.all([loadStatus(machineId, session), loadLease(machineId, session)]);
  if (selectedMachineId !== machineId || selectedSession !== session) return;
  await connections.get(machineId)?.attach(session);
}

function renderTerminalConnecting(machineId: string, session: string): void {
  if (selectedMachineId !== machineId || selectedSession !== session) return;
  const grid = document.querySelector<HTMLElement>("#conversation-stage");
  if (grid?.dataset.sessionKey !== sessionKey(machineId, session)) return;
  const placeholder = grid.querySelector<HTMLElement>(":scope > .empty");
  if (!placeholder) return;
  showOpeningInto(placeholder, CONVERSATION_OPENING, openingDelay(sessionKey(machineId, session)));
}

const conversationOpenedAt = new Map<string, number>();

function openingDelay(key: string, now = Date.now()): number {
  const since = conversationOpenedAt.get(key);
  return since === undefined ? OPENING_MOTION_DELAY_MS : OPENING_MOTION_DELAY_MS - (now - since);
}

function clearDisconnectedState(grid: HTMLElement): void {
  grid.classList.remove("terminal-disconnected");
  grid.style.removeProperty("--outage-banner-space");
  grid.querySelector(".terminal-disconnected-banner")?.remove();
  const shown = document.querySelector<HTMLElement>("#toast");
  if (shown) placeToastClearOfBanner(shown);
}

let refreshConnectionLog: (() => void) | undefined;
function openConnectionLog(machineId: string): void {
  let dialog = document.querySelector<HTMLDialogElement>("#connection-log");
  if (!dialog) {
    dialog = document.createElement("dialog");
    dialog.id = "connection-log";
    dialog.className = "connection-log";
    dialog.setAttribute("aria-labelledby", "connection-log-title");
    dialog.innerHTML = '<section><header><div><p class="connection-log-eyebrow"></p><h2 id="connection-log-title">Connection log</h2></div><form method="dialog"><button type="submit" aria-label="Close connection log">×</button></form></header><p class="connection-log-summary" data-testid="connection-log-summary" aria-live="off"></p><button type="button" class="connection-log-export" disabled>Export safe diagnostics</button><details class="connection-log-technical" data-testid="connection-log-technical"><summary>Technical details</summary><p class="connection-log-evidence" data-testid="connection-log-evidence"></p><pre data-testid="connection-log-output">Running diagnostics…</pre></details></section>';
    const closing = dialog;
    dialog.querySelector("form")!.addEventListener("submit", (event) => { event.preventDefault(); dismissModal(closing); });
    document.body.append(dialog);
  }
  const output = dialog.querySelector("pre")!;
  const summary = dialog.querySelector<HTMLElement>(".connection-log-summary")!;
  const technical = dialog.querySelector<HTMLElement>(".connection-log-evidence")!;
  const machineLabel = machines.get(machineId)?.label ?? "this machine";
  dialog.querySelector<HTMLElement>(".connection-log-eyebrow")!.textContent = machines.get(machineId)?.label ?? "Machine";
  const download = dialog.querySelector<HTMLButtonElement>(".connection-log-export")!;
  download.disabled = true;
  const update = () => {
    const state = machineId === selectedMachineId && selectedSession ? conversationStatusState(machineId, selectedSession) : machineFooterConnection(machineId);
    const cause = state?.cause;
    const retry = state?.nextRetryAt !== undefined ? `Next retry in ${Math.max(0, Math.ceil((state.nextRetryAt - Date.now()) / 1000))}s.`
      : state?.phase === "live" ? (state.degraded ? "Checking the connection now." : "Connected now.")
        : state?.phase === "failed" ? (state.fatal === true || state.authFailure ? "Cassy won't retry this by itself." : "Retrying.")
          : "Connecting now.";
    const evidence = cause ? `${cause.status === undefined ? "" : ` Measured HTTP status: ${cause.status}.`}${cause.closeCode === undefined ? "" : ` Measured socket close: ${cause.closeCode}.`}${cause.permission === undefined || cause.permission === "unknown" ? "" : ` Measured local-network permission: ${cause.permission}.`}` : "";
    summary.textContent = `${cause ? `${machineLabel}: ${CAUSE_COPY[cause.code].title}. ${CAUSE_COPY[cause.code].action}` : `${machineLabel}: nothing is failing now.`} ${retry} Last successful connection: ${state?.lastSuccessAt ? clockLabel(state.lastSuccessAt) : "not measured in this visit"}.`;
    const technicalText = cause ? `Layer: ${cause.layer}.${evidence}${CAUSE_COPY[cause.code].detail ? ` ${CAUSE_COPY[cause.code].detail}` : ""}` : "";
    if (technical.textContent !== technicalText) technical.textContent = technicalText;
    technical.hidden = technicalText === "";
  };
  update();
  const timer = window.setInterval(update, 1000);
  refreshConnectionLog = update;
  dialog.addEventListener("close", () => { window.clearInterval(timer); if (refreshConnectionLog === update) refreshConnectionLog = undefined; }, { once: true });
  output.textContent = "Running diagnostics…";
  openModal(dialog);
  void connections.get(machineId)?.diagnose().then((result) => {
    const json = JSON.stringify(result, null, 2);
    output.textContent = json;
    download.disabled = new TextEncoder().encode(json).byteLength > 65_536;
    download.onclick = () => {
      const url = URL.createObjectURL(new Blob([json], { type: "application/json" }));
      const link = document.createElement("a");
      link.href = url; link.download = "commander-connection-diagnostics.json";
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(url), 0);
    };
  }).catch((error) => {
    output.textContent = "Diagnostics unavailable. The connection cause above remains available.";
  });
}

function sessionOnlyDrop(machineId: string, session: string): boolean {
  return attachStates.get(sessionKey(machineId, session))?.sessionOnly === true && connectionStates.get(machineId)?.phase === "live";
}

function conversationLabel(machineId: string, session: string): string {
  return projectTitle(sessions.get(machineId)?.find((item) => item.name === session)?.project_dir) || session;
}

function bannerStatesConnection(machineId: string, session: string | undefined): boolean {
  if (!session) return false;
  const grid = document.querySelector<HTMLElement>("#conversation-stage");
  if (grid?.dataset.sessionKey !== sessionKey(machineId, session) || !grid.querySelector(":scope > .conversation-thread-slot")) return false;
  const snapshot = attachStates.get(sessionKey(machineId, session)) ?? connectionStates.get(machineId);
  return snapshot !== undefined && shouldRetainDisconnectedFrame(snapshot);
}

function renderConnectionSurface(machineId: string, session: string, snapshot: ConnectionState, now = Date.now()): void {
  if (selectedMachineId !== machineId || selectedSession !== session) return;
  const grid = document.querySelector<HTMLElement>("#conversation-stage");
  if (grid?.dataset.sessionKey !== sessionKey(machineId, session)) return;
  if (sessions.get(machineId)?.find((item) => item.name === session)?.ended) { clearDisconnectedState(grid); return; }
  const machineState = connectionStates.get(machineId);
  if (machineState?.fatal === true || machineState?.authFailure) snapshot = machineState;
  const where = machines.get(machineId)?.label ?? "the machine";
  const hasLastFrame = grid.querySelector(":scope > .conversation-thread-slot") !== null;
  if (hasLastFrame && shouldRetainDisconnectedFrame(snapshot)) {
    const view = disconnectedView(snapshot, now);
    let banner = grid.querySelector<HTMLElement>(".terminal-disconnected-banner");
    if (!banner) {
      banner = document.createElement("div");
      banner.className = "terminal-disconnected-banner";
      banner.dataset.testid = "terminal-disconnected-banner";
      grid.prepend(banner);
    }
    const sessionOnly = sessionOnlyDrop(machineId, session);
    const pairingLost = Boolean(snapshot.authFailure ?? connectionStates.get(machineId)?.authFailure);
    let words = banner.querySelector<HTMLElement>(":scope > .banner-text");
    if (!words) {
      words = document.createElement("span");
      words.className = "banner-text";
      words.setAttribute("role", "status");
      words.setAttribute("aria-label", "Outage");
      banner.replaceChildren(words);
    }
    const unsteady = !pairingLost && snapshot.phase === "live" && snapshot.degraded;
    const sentence = pairingLost
      ? pairingLostBanner(where)
      : unsteady
        ? unsteadyBanner(where)
        : sessionOnly
          ? sessionReconnectingBanner(conversationLabel(machineId, session), where, snapshot.fatal === true)
          : lostConnectionBanner(where, snapshot.fatal === true, snapshot.reason);
    if (words.textContent !== sentence) words.textContent = sentence;
    const repair = banner.querySelector<HTMLButtonElement>(":scope > .banner-repair");
    if (pairingLost && !repair) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "banner-repair";
      button.textContent = "Re-pair";
      button.setAttribute("aria-label", `Re-pair ${where}`);
      button.onclick = () => openRepairDialog(machineId);
      banner.append(button);
    } else if (!pairingLost && repair) {
      repair.remove();
    }
    banner.dataset.scope = pairingLost ? "pairing" : unsteady ? "unsteady" : sessionOnly ? "session" : "machine";
    if (!banner.querySelector(".banner-diagnose")) {
      const details = document.createElement("button");
      details.type = "button"; details.className = "banner-diagnose";
      details.textContent = "Details"; details.setAttribute("aria-label", "Connection details");
      details.onclick = () => openConnectionLog(machineId);
      banner.append(details);
    }
    banner.dataset.attempt = String(view.attempt);
    grid.classList.add("terminal-disconnected");
    const space = `${Math.ceil(banner.getBoundingClientRect().height + 2 * 8)}px`;
    if (grid.style.getPropertyValue("--outage-banner-space") !== space) grid.style.setProperty("--outage-banner-space", space);
    const shown = document.querySelector<HTMLElement>("#toast.visible");
    if (shown) placeToastClearOfBanner(shown);
    return;
  }
  clearDisconnectedState(grid);
  if (snapshot.phase === "live") return;
  const placeholder = grid.querySelector<HTMLElement>(":scope > .empty");
  if (!placeholder) return;
  renderConnectionSurfaceInto(placeholder, session, snapshot, {
    retry: () => { void connections.get(machineId)?.attach(session); },
    diagnose: () => openConnectionLog(machineId),
    repair: () => openRepairDialog(machineId),
  }, now, {
    openingTitle: CONVERSATION_OPENING,
    repairLabel: `Re-pair ${where}`,
    quietOpening: true,
    quietRetry: "session" in snapshot && firstAttachRetry(snapshot as AttachSnapshot, sessionsEverLive.has(sessionKey(machineId, session))),
  });
}

function syncConnectionViewTicker(): void {
  if (connectionViewTicker !== undefined) window.clearInterval(connectionViewTicker);
  connectionViewTicker = undefined;
  const connection = activeConnection();
  if (!selectedMachineId || !selectedSession || !connection) return;
  const snapshot = connection.attachSnapshot(selectedSession) ?? connection.snapshot();
  if (snapshot.phase === "live" && !snapshot.degraded) return;
  if (snapshot.fatal === true) return;
  const machineId = selectedMachineId;
  const session = selectedSession;
  connectionViewTicker = window.setInterval(() => {
    const current = connection.attachSnapshot(session) ?? connection.snapshot();
    renderConnectionSurface(machineId, session, current);
  }, 1_000);
}

function renderTerminalFailure(machineId: string, session: string, detail: string): void {
  if (selectedMachineId !== machineId || selectedSession !== session) return;
  const grid = document.querySelector<HTMLElement>("#conversation-stage");
  if (grid?.dataset.sessionKey !== sessionKey(machineId, session)) return;
  const placeholder = grid.querySelector<HTMLElement>(":scope > .empty");
  if (!placeholder) return;
  const key = sessionKey(machineId, session);
  if (firstAttachRetry(attachStates.get(key), sessionsEverLive.has(key))) return;
  const message = document.createElement("p");
  message.textContent = `Can't open this conversation: ${detail}`;
  const retry = document.createElement("button");
  retry.className = "primary retry-terminal";
  retry.textContent = "Try again";
  retry.onclick = () => {
    if (sessions.get(machineId)?.find((item) => item.name === session)?.ended) return;
  renderTerminalConnecting(machineId, session);
    void connections.get(machineId)?.attach(session);
  };
  placeholder.classList.remove("conversation-opening");
  placeholder.classList.add("terminal-state");
  placeholder.replaceChildren(message, retry);
}

const statusRefresh = new StatusRefresh();
const epicStatusReads = new Map<string, Promise<void>>();
const epicStatusAgain = new Set<string>();
function selectedProjectKey(): string | undefined {
  const session = selectedMachineId && selectedSession ? sessions.get(selectedMachineId)?.find(item => item.name === selectedSession) : undefined;
  return session && selectedMachineId ? epicProjectKey(selectedMachineId, session) : undefined;
}
function epicProjectKey(machineId: string, session: HubSession): string {
  return sessionProjectKey({ project: session.project, projectDir: session.project_dir, key: sessionKey(machineId, session.name) });
}
function epicSessions(): { machineId: string; session: HubSession }[] {
  const running = new Map([...sessions].map(([machineId, roster]) => [machineId, roster.filter(item => sessionRunning(item) && !item.dormant)] as const));
  return projectSessions(running, selectedProjectKey(), epicProjectKey);
}
function refreshEpicSessions(machineId: string, peersOnly = false): void {
  for (const { session } of epicSessions().filter(item => item.machineId === machineId)) {
    if (peersOnly && machineId === selectedMachineId && session.name === selectedSession) continue;
    if (!session.unreachable) void loadStatus(machineId, session.name);
  }
}

const CARD_STATUS_MS = 60_000;
const cardStatusAt = new Map<string, number>();
function refreshCardStatuses(machineId: string, items: readonly HubSession[]): void {
  const now = Date.now();
  for (const item of items) {
    if (!sessionRunning(item) || item.dormant || !sessionReachable(item)) continue;
    const key = sessionKey(machineId, item.name);
    if (now - (cardStatusAt.get(key) ?? -Infinity) < CARD_STATUS_MS) continue;
    cardStatusAt.set(key, now);
    void loadStatus(machineId, item.name);
  }
}

async function loadStatus(machineId: string, session: string): Promise<void> {
  const connection = connections.get(machineId);
  const machine = machines.get(machineId);
  const key = sessionKey(machineId, session);
  if (!connection || !machine) { if (statusPending.delete(key)) render(); return; }
  if (!statuses.has(key)) statusPending.add(key);
  if (epicStatusReads.has(key)) {
    epicStatusAgain.add(key);
    return epicStatusReads.get(key);
  }
  const read = statusRefresh.request(key, () => connection.status(session), (status) => {
    statusFailures.delete(key);
    statuses.set(sessionKey(machineId, session), status);
    themes.observeSceneMerges(machineId, (status.epics ?? []) as FleetTask[], [...((status.tasks_in_progress ?? []) as FleetTask[]), ...((status.tasks_ready ?? []) as FleetTask[])]);
    statusReceivedAt.set(key, performance.now());
    statusReceivedWall.set(key, Date.now());
    statusPending.delete(key);
    for (const [viewKey, view] of conversationViews) if (viewKey === key || viewKey.startsWith(`${key}:`)) view.update();
    render();
  }, () => {
    statusFailures.add(key);
    statusPending.delete(key);
    render();
  }).finally(() => {
    epicStatusReads.delete(key);
    if (epicStatusAgain.delete(key)) void loadStatus(machineId, session);
  });
  epicStatusReads.set(key, read);
  await read;
}

async function loadLease(machineId: string, session: string): Promise<void> {
  const key = sessionKey(machineId, session);
  const epoch = paneLeaseEpochs.get(key);
  if (!paneControlIsHere(machineId, session)) return;
  try {
    await paneLeaseChanges.get(key)?.catch(() => {});
    const state = await connections.get(machineId)?.lease(session);
    if (paneLeaseEpochs.get(key) !== epoch || !paneControlIsHere(machineId, session)) return;
    const pressed = document.activeElement instanceof HTMLElement && document.activeElement.closest(".conversation-reading.thread") ? document.activeElement : null;
    let holderChanged = false;
    if (state) {
      const key = sessionKey(machineId, session);
      const previousLease = leases.get(key);
      leases.set(key, state);
      const expiryTimer = leaseExpiryTimers.get(key);
      if (expiryTimer !== undefined) window.clearTimeout(expiryTimer);
      leaseExpiryTimers.delete(key);
      const heldElsewhere = !state.held_by_me && Boolean(state.controller_label);
      const watching = heldElsewhere && selectedMachineId === machineId && selectedSession === session;
      const expiryDelay = state.expires_at ? Math.max(0, new Date(state.expires_at).getTime() - Date.now() + 100) : undefined;
      const delay = watching ? Math.min(expiryDelay ?? Infinity, FOREIGN_LEASE_RECHECK_MS) : expiryDelay;
      if (delay !== undefined) leaseExpiryTimers.set(key, window.setTimeout(() => void loadLease(machineId, session), delay));
      holderChanged = previousLease?.controller_label !== state.controller_label || previousLease?.held_by_me !== state.held_by_me;
      if (holderChanged) updateConversationViews();
      if (state.held_by_me) startLeaseHeartbeat(machineId, session);
    }
    render();
    if (pressed && holderChanged && selectedMachineId === machineId && selectedSession === session) {
      landFocus([messageControl(pressed)], { keep: true, nextTask: true, waitMs: 1_000, since: pressed });
    }
  } catch {  }
}

function supervisorPane(machineId: string, session: string, state: SessionState | undefined = sessionStates.get(sessionKey(machineId, session))): string | undefined {
  if (!state) return undefined;
  const visible = readablePanes(state.panes);
  return (visible.find((pane) => pane.kind === "Supervisor") ?? visible[0])?.id;
}

async function renderSessionState(machineId: string, session: string, state: SessionState, scrollback?: Record<string, number[][]>): Promise<void> {
  const selectedKey = sessionKey(machineId, session);
  const previous = sessionStates.get(selectedKey);
  sessionStates.set(selectedKey, state);
  if (previous?.queued_reload_reason !== state.queued_reload_reason || previous?.queued_reload_requires_restart !== state.queued_reload_requires_restart) renderConversationList();
  if (scrollback) {
    for (const [pane, chunks] of Object.entries(scrollback)) {
      paneOutput.set(paneKey(machineId, session, pane), appendOutputTail(undefined, new Uint8Array(chunks.flat())));
    }
  }
  if (selectedMachineId !== machineId || selectedSession !== session) return;
  const grid = document.querySelector<HTMLElement>("#conversation-stage");
  if (!grid) return;
  handFocusFromConnectionCard(grid);
  const paneId = supervisorPane(machineId, session, state);
  if (paneId === undefined) {
    for (const key of [...mountedThreads]) if (key.startsWith(`${machineId}:${session}:`)) releaseThread(key);
    const empty = document.createElement("div");
    empty.className = "empty empty-pane-slot";
    const emptyTitle = document.createElement("p");
    emptyTitle.className = "empty-title";
    emptyTitle.textContent = "The supervisor hasn't started yet";
    const emptyHint = document.createElement("p");
    emptyHint.className = "empty-hint";
    emptyHint.textContent = "The conversation opens here as soon as the session starts its supervisor.";
    empty.replaceChildren(emptyTitle, emptyHint);
    grid.replaceChildren(empty);
    syncEarlyThread();
    syncConversationActions();
    return;
  }
  const earlyActive = document.activeElement;
  if (earlyActive instanceof HTMLElement && grid.querySelector(":scope > .conversation-early")?.contains(earlyActive)) {
    landFocus([focusTargets.thread], { keep: true, nextTask: true, waitMs: 2_000, since: earlyActive });
  }
  grid.querySelector(":scope > .empty")?.remove();
  const slot = ensureConversationStage(grid);
  syncEarlyThread();
  const key = paneKey(machineId, session, paneId);
  for (const other of [...mountedThreads]) {
    if (other.startsWith(`${machineId}:${session}:`) && other !== key) releaseThread(other);
  }
  mountConversation(key, slot);
  mountedThreads.add(key);
  syncRawOutput();
  syncConversationActions();
}

function conversationOutageReason(machine: StoredMachine, session: string): string | undefined {
  const state = conversationConnection(machine.id, session);
  if (state === undefined || state.phase === "live") return undefined;
  const machineState = connectionStates.get(machine.id);
  const outage = sessionsEverLive.has(sessionKey(machine.id, session))
    || (machineState !== undefined && machineState.phase !== "live" && lastLiveAt.has(machine.id));
  if (!outage) return undefined;
  if (machineState?.authFailure) return pairingControlsReason(machine.label);
  if (sessionOnlyDrop(machine.id, session)) return sessionOutageControlsReason(conversationLabel(machine.id, session));
  if (machineState?.fatal === true) return `${fatalConnectionRecovery(machineState.reason)} Interrupt and raw output wait until then.`;
  return outageControlsReason(machine.label);
}

function interruptUnavailableReason(): string | undefined {
  const machine = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  const session = selectedSession;
  if (!machine || !session) return "Open a conversation to interrupt its supervisor.";
  if (sessions.get(machine.id)?.find((item) => item.name === session)?.ended) return "This session ended. Start or resume a supervisor from New session.";
  const outage = conversationOutageReason(machine, session);
  if (outage) return outage;
  if (conversationConnection(machine.id, session)?.phase !== "live" || !machineInfo.has(machine.id)) return "Interrupt works once the conversation is connected.";
  if (!hubSupports(machine.id, "daemon_attach")) return `The hub on ${machine.label} is too old to take interrupts from Cassy Cloud. Upgrade it, then reconnect this machine.`;
  if (!machine.scopes.includes("pane-interrupt")) return `This browser was paired without permission to interrupt. Run cas hub pair --origin ${location.origin} on ${machine.label}, open the new pairing link here, and approve control access.`;
  if (!supervisorPane(machine.id, session)) return "The supervisor hasn't started yet, so there is nothing to interrupt.";
  return undefined;
}

function rawOutputUnavailableReason(): string | undefined {
  const machine = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  const session = selectedSession;
  if (!machine || !session) return "Open a conversation to read its raw output.";
  const outage = conversationOutageReason(machine, session);
  if (outage) return outage;
  if (!selectedPane()) return "Raw output appears once the conversation is connected.";
  return undefined;
}

function selectedPane(): { key: string; machineId: string; session: string; paneId: string } | undefined {
  if (!selectedMachineId || !selectedSession) return undefined;
  const paneId = supervisorPane(selectedMachineId, selectedSession);
  const key = paneId === undefined ? undefined : paneKey(selectedMachineId, selectedSession, paneId);
  return key && paneId !== undefined && mountedThreads.has(key) ? { key, machineId: selectedMachineId, session: selectedSession, paneId } : undefined;
}

const pairBarBound = new WeakSet<HTMLElement>();
function bindPairBarRule(dialog: HTMLDialogElement): void {
  const scroller = dialog.querySelector<HTMLElement>(":scope > .pair-flow, :scope > #pair-form");
  const bar = scroller?.querySelector<HTMLElement>(":scope > .dialog-actions");
  if (!scroller || !bar || pairBarBound.has(scroller)) return;
  pairBarBound.add(scroller);
  const sync = () => {
    if (!dialog.open) return;
    bar.classList.toggle("fields-beneath", scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight > 1);
  };
  scroller.addEventListener("scroll", sync, { passive: true });
  if (typeof ResizeObserver !== "undefined") {
    const observer = new ResizeObserver(sync);
    observer.observe(scroller);
    for (const child of scroller.children) observer.observe(child);
  }
  sync();
}

function skipToConversation(): void {
  const main = document.querySelector<HTMLElement>(".conversation-main");
  const first = [...(main?.querySelectorAll<HTMLElement>("button, [href], input, textarea, [tabindex]:not([tabindex='-1'])") ?? [])]
    .find((node) => node.getClientRects().length > 0 && !(node as HTMLButtonElement).disabled && !node.closest("[hidden], [inert]"));
  first?.focus();
}

function syncConversationActions(): void {
  retireStaleToast();
  syncControlHolder();
  syncCassyBadge();
  applyActionAvailability(document.querySelector<HTMLButtonElement>("#conversation-interrupt"), document.querySelector<HTMLElement>("#conversation-interrupt-reason"), interruptUnavailableReason());
  applyActionAvailability(document.querySelector<HTMLButtonElement>("#conversation-raw-output"), document.querySelector<HTMLElement>("#conversation-raw-output-reason"), rawOutputUnavailableReason());
  const showWork = document.querySelector<HTMLButtonElement>("#conversation-show-work");
  showWork?.setAttribute(phoneLayout() ? "aria-checked" : "aria-pressed", String(workPicture.showWork));
  applyActionAvailability(showWork, document.querySelector<HTMLElement>("#conversation-show-work-reason"), showWorkUnavailableReason());
}

function showWorkUnavailableReason(): string | undefined {
  if (!selectedMachineId || !selectedSession) return "Open a conversation to see its work.";
  if (attachStates.get(sessionKey(selectedMachineId, selectedSession))?.phase !== "live" && !workPicture.supported(selectedMachineId, selectedSession)) return "Work shows once the conversation is connected.";
  if (!workPicture.supported(selectedMachineId, selectedSession)) return "This machine's Cassy does not serve work yet. Update Cassy there to see work.";
  return undefined;
}

function toggleShowWork(): void {
  const reason = showWorkUnavailableReason();
  if (reason && !workPicture.showWork) {
    const thread = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
    toast(reason, { thread, until: () => showWorkUnavailableReason() !== reason });
    return;
  }
  workPicture.setShowWork(!workPicture.showWork);
  countUsage("show-work.toggle");
  syncConversationActions();
}

function syncCassyBadge(): void {
  const host = document.querySelector<HTMLElement>(".conversation-identity .conversation-host");
  if (!host) return;
  const item = selectedMachineId && selectedSession ? sessions.get(selectedMachineId)?.find(session => session.name === selectedSession) : undefined;
  const live = item && !item.ended && !item.dormant && item.liveness === "live";
  const warning = live ? supervisorBuildWarning(item.supervisor_build) : undefined;
  const notice = live ? supervisorBuildNotice(item.supervisor_build) : undefined;
  const running = item?.supervisor_build?.version ?? item?.mcp_version;
  const text = warning ?? notice ?? (live ? cassyLoadedBadge(running, item.mcp_loaded_at) : undefined);
  const parts = live ? cassyLoaded(running, item.mcp_loaded_at) : undefined;
  let badge = host.querySelector<HTMLElement>(":scope > #conversation-cassy");
  if (!text) { if (badge) { badge.remove(); scheduleConversationLayout(); } return; }
  if (badge?.dataset.badge === text) return;
  if (!badge) { badge = document.createElement("span"); badge.id = "conversation-cassy"; badge.dataset.testid = "conversation-cassy"; host.append(badge); }
  badge.className = `supervisor-version ${warning ? "update-available" : "loaded"}`;
  badge.dataset.badge = text; badge.title = text;
  if (warning || notice || !parts) badge.textContent = text;
  else badge.replaceChildren(...loadedBadgeContent(document, parts));
  scheduleConversationLayout();
}

function syncControlHolder(): void {
  const host = document.querySelector<HTMLElement>(".conversation-identity .conversation-host");
  if (!host) return;
  const key = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
  const lease = key ? leases.get(key) : undefined;
  const holder = lease && !lease.held_by_me ? lease.controller_label || undefined : undefined;
  let note = host.querySelector<HTMLElement>(":scope > #conversation-control");
  if (!holder) {
    if (note) { note.remove(); scheduleConversationLayout(); }
    return;
  }
  if (!note) { note = document.createElement("span"); note.id = "conversation-control"; note.dataset.testid = "conversation-control"; host.append(note); }
  if (note.dataset.holder === holder) return;
  note.dataset.holder = holder;
  const separator = document.createElement("span"); separator.setAttribute("aria-hidden", "true"); separator.textContent = " · ";
  note.replaceChildren(separator, `${holder} in control`);
  scheduleConversationLayout();
}

const interruptsInFlight = new Set<string>();

async function interruptSupervisor(): Promise<void> {
  const reason = interruptUnavailableReason();
  const thread = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
  if (reason) { toast(reason, { thread, until: () => interruptUnavailableReason() !== reason }); return; }
  const machine = machines.get(selectedMachineId!)!;
  const session = selectedSession!;
  const key = sessionKey(machine.id, session);
  const paneId = supervisorPane(machine.id, session);
  if (paneId === undefined || interruptsInFlight.has(key)) return;
  interruptsInFlight.add(key);
  try {
    const lease = leases.get(key);
    let holder = lease && !lease.held_by_me ? lease.controller_label ?? undefined : undefined;
    if (lease?.held_by_me !== true) {
      const force = Boolean(holder && machine.scopes.includes("hub-admin"));
      const take = await takeControlForInterrupt(machine, session, force);
      holder ??= take.holder;
      if (!take.taken) {
        toast(holder
          ? `${holder} is in control of this session. Interrupt works once it releases control, or from a pairing with administrator access, which can take over.`
          : "Couldn't take control of this session to interrupt it. Check that it's live, then try again.", { thread: key, failure: true });
        return;
      }
    }
    const took = holder ? `Took control from ${holder}. ` : "";
    if (!sendControl(machine.id, session, { InterruptPane: { pane_id: paneId } })) {
      if (took) toast(`${took}The interrupt didn't go through; try again once the conversation is live.`, { thread: key, failure: true });
      return;
    }
    countUsage("supervisor.control");
    const queued = supervisorCommands.get(key)?.visibleReceipts.find((receipt) => receipt.phase === "queued");
    toast(`${took}Interrupt sent to ${supervisorPhrase(machine.id, session)}.${queued ? ` Last reported before it: ${queued.detail}` : ""}`, { thread: key });
  } finally {
    interruptsInFlight.delete(key);
  }
}

let rawOutput: { key: string; view: TranscriptView; source: ScrollbackTail | OutputBytesSource } | undefined;
let rawOutputThread: string | undefined;
let rawOutputRefreshTimer: number | undefined;
const RAW_OUTPUT_REFRESH_MS = 400;
let rawOutputRetryTimer: number | undefined;
const RAW_OUTPUT_RETRY_MS = 1_000;

function onRawOutputToggle(dialog: HTMLDialogElement, event: MouseEvent): boolean {
  const toggle = document.querySelector<HTMLButtonElement>("#conversation-raw-output");
  if (!toggle || event.target !== dialog) return false;
  const within = (box: DOMRect) => event.clientX >= box.left && event.clientX < box.right && event.clientY >= box.top && event.clientY < box.bottom;
  return within(toggle.getBoundingClientRect()) && !within(dialog.getBoundingClientRect());
}

function rawOutputDialog(): HTMLDialogElement {
  let dialog = document.querySelector<HTMLDialogElement>("#raw-output");
  if (dialog) return dialog;
  dialog = document.createElement("dialog");
  dialog.id = "raw-output";
  dialog.className = "raw-output-drawer";
  dialog.setAttribute("aria-labelledby", "raw-output-title");
  dialog.setAttribute("aria-describedby", "raw-output-subject");
  dialog.innerHTML = rawOutputDrawerMarkup();
  document.body.append(dialog);
  const opened = dialog;
  opened.querySelector<HTMLButtonElement>(".raw-output-close")!.onclick = () => { dismissModal(opened); };
  // The modal makes the header inert, so a press on the visible Raw output button
  // lands on the backdrop, whose events target the dialog. Both ends of the press
  // must be on the button: a drag out of the transcript also clicks the dialog.
  let pressedToggle = false;
  opened.addEventListener("pointerdown", (event) => { pressedToggle = onRawOutputToggle(opened, event); });
  opened.addEventListener("click", (event) => {
    if (pressedToggle && onRawOutputToggle(opened, event)) dismissModal(opened);
    pressedToggle = false;
  });
  opened.addEventListener("close", () => {
    if (selectedMachineId && selectedSession && rawOutputThread === sessionKey(selectedMachineId, selectedSession)) {
      releasePaneControl(selectedMachineId, selectedSession);
    }
    releaseRawOutputView();
    rawOutputThread = undefined;
    const toggle = document.querySelector<HTMLButtonElement>("#conversation-raw-output");
    toggle?.setAttribute("aria-expanded", "false");
  });
  return opened;
}

let timelineWorker: { machineId: string; session: string; worker: string } | undefined;

function timelineHandlers(): Parameters<typeof renderWorkerTimeline>[4] {
  return {
    readOlder: () => { if (timelineWorker) { workPicture.readOlder({ machineId: timelineWorker.machineId, session: timelineWorker.session, agent: timelineWorker.worker }); syncWorkerTimeline(); } },
    closed: () => {
      timelineWorker = undefined;
      workPicture.watchTimeline(undefined);
    },
    rawOutput: openRawOutput,
  };
}

function openWorkerTimeline(machineId: string, session: string, worker: string): void {
  timelineWorker = { machineId, session, worker };
  const dialog = workerTimelineDialog(document, timelineHandlers());
  workPicture.watchTimeline({ machineId, session, agent: worker });
  syncWorkerTimeline();
  if (!dialog.open) { countUsage("worker.timeline"); openModal(dialog, { fallbackOpener: `.status-timeline[data-worker="${CSS.escape(worker)}"]` }); }
}

function syncWorkerTimeline(): void {
  const dialog = document.querySelector<HTMLDialogElement>("#worker-timeline");
  if (!dialog?.open && !timelineWorker) return;
  if (!dialog || !timelineWorker) return;
  const { machineId, session, worker } = timelineWorker;
  const status = statuses.get(sessionKey(machineId, session));
  const agent = ((status?.agents as FleetAgent[] | undefined) ?? []).find((candidate) => candidate.name === worker);
  const tasks = [...((status?.tasks_in_progress as FleetTask[] | undefined) ?? []), ...((status?.tasks_ready as FleetTask[] | undefined) ?? [])];
  const task = agent?.current_task ?? undefined;
  const unavailable = workPicture.timelineSupported(machineId, session) ? undefined : "This machine's Cassy does not serve worker timelines yet. Update Cassy there, or read the worker's terminal on the machine.";
  renderWorkerTimeline(dialog, {
    worker,
    stateLabel: workerState(workerProgress([worker], agent ? [agent] : [], tasks)[0]!, tasks),
    ...(agent?.status ? { status: agent.status } : {}),
    ...(task ? { task } : {}),
    ...(task && tasks.find((candidate) => candidate.id === task)?.title ? { taskTitle: String(tasks.find((candidate) => candidate.id === task)!.title) } : {}),
    ...(unavailable ? { unavailable } : {}),
  }, workPicture.stream(machineId, session, worker), workPicture.rows(machineId, session, worker), timelineHandlers());
}

function openRawOutput(): void {
  const reason = rawOutputUnavailableReason();
  if (reason) {
    const thread = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
    toast(reason, { thread, until: () => rawOutputUnavailableReason() !== reason });
    return;
  }
  if (!selectedMachineId || !selectedSession) return;
  const dialog = rawOutputDialog();
  rawOutputThread = sessionKey(selectedMachineId, selectedSession);
  const phrase = supervisorPhrase(selectedMachineId, selectedSession);
  dialog.querySelector<HTMLElement>("#raw-output-subject")!.textContent = `What ${phrase}'s terminal shows, as text. Read-only.`;
  if (!dialog.open) { countUsage("supervisor.control"); openModal(dialog, { fallbackOpener: "#conversation-raw-output" }); }
  document.querySelector<HTMLButtonElement>("#conversation-raw-output")?.setAttribute("aria-expanded", "true");
  syncRawOutput();
}

function releaseRawOutputView(): void {
  window.clearTimeout(rawOutputRefreshTimer);
  rawOutputRefreshTimer = undefined;
  window.clearTimeout(rawOutputRetryTimer);
  rawOutputRetryTimer = undefined;
  if (!rawOutput) return;
  rawOutput.view.dispose();
  rawOutput.view.element.remove();
  rawOutput = undefined;
}

function refreshRawOutput(machineId: string, session: string): void {
  if (!rawOutput?.key.startsWith(`${sessionKey(machineId, session)}:`) || rawOutputRefreshTimer !== undefined) return;
  rawOutputRefreshTimer = window.setTimeout(() => {
    rawOutputRefreshTimer = undefined;
    if (rawOutput?.source instanceof ScrollbackTail) rawOutput.source.refresh();
    paintRawOutput();
  }, RAW_OUTPUT_REFRESH_MS);
}

function paintRawOutput(): void {
  const notice = document.querySelector<HTMLElement>("#raw-output .raw-output-empty");
  if (!notice) return;
  rawOutput?.view.update();
  const source = rawOutput?.source;
  const text = !rawOutput ? RAW_OUTPUT_NOTICE.disconnected
    : !rawOutput.view.isBlank ? undefined
    : RAW_OUTPUT_NOTICE[source instanceof ScrollbackTail ? source.state : "noOutput"];
  notice.hidden = text === undefined;
  if (text !== undefined && notice.textContent !== text) notice.textContent = text;
  if (!(source instanceof ScrollbackTail) || source.state === "settled" || rawOutputRetryTimer !== undefined) return;
  rawOutputRetryTimer = window.setTimeout(() => {
    rawOutputRetryTimer = undefined;
    if (rawOutput?.source instanceof ScrollbackTail) rawOutput.source.retry();
    paintRawOutput();
  }, RAW_OUTPUT_RETRY_MS);
}

function acceptRawOutputPage(machineId: string, session: string, page: ScrollbackPage): void {
  if (rawOutput?.key !== paneKey(machineId, session, page.pane_id) || !(rawOutput.source instanceof ScrollbackTail)) return;
  if (rawOutput.source.accept(page)) paintRawOutput();
}

function syncRawOutput(): void {
  const dialog = document.querySelector<HTMLDialogElement>("#raw-output");
  if (!dialog?.open) { releaseRawOutputView(); return; }
  const thread = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
  if (thread !== rawOutputThread) { closeModal(dialog); return; }
  const current = selectedPane();
  const connection = current ? connections.get(current.machineId) : undefined;
  const bootstrap = current ? connection?.paneBootstrap(current.session, current.paneId) : undefined;
  const stale = rawOutput && (rawOutput.key !== current?.key || (rawOutput.source instanceof ScrollbackTail ? rawOutput.source.generation !== bootstrap?.epoch : bootstrap !== undefined));
  if (stale) releaseRawOutputView();
  if (current && !rawOutput) {
    const source = bootstrap
      ? new ScrollbackTail(current.paneId, bootstrap.epoch, bootstrap.scrollback_end_row,
        (start, count) => connection?.requestScrollback(current.session, current.paneId, bootstrap.epoch, start, count) ?? false)
      : new OutputBytesSource(() => paneOutput.get(current.key));
    const view = new TranscriptView(document, source);
    view.element.setAttribute("aria-label", "Raw output");
    dialog.querySelector<HTMLElement>(".raw-output-body")!.append(view.element);
    rawOutput = { key: current.key, view, source };
    if (source instanceof ScrollbackTail) source.open();
  }
  paintRawOutput();
}

function hubSupports(machineId: string, capability: string): boolean {
  return machineInfo.get(machineId)?.capabilities.includes(capability) === true;
}

function sendControl(machineId: string, session: string, message: unknown): boolean {
  if (connections.get(machineId)?.send(session, message)) return true;
  if (connections.get(machineId)?.holdsMessages()) return false;
  const attach = attachStates.get(sessionKey(machineId, session));
  if (!attach || attach.phase === "live" || attach.phase === "idle") toast("The conversation is reconnecting", { thread: sessionKey(machineId, session) });
  return false;
}

function paneControlIsHere(machineId: string, session: string): boolean {
  return selectedMachineId === machineId && selectedSession === session && !document.hidden;
}

function changePaneLease<T>(key: string, change: () => Promise<T>): Promise<T> {
  const next = (paneLeaseChanges.get(key) ?? Promise.resolve()).catch(() => {}).then(change);
  paneLeaseChanges.set(key, next);
  void next.finally(() => {
    if (paneLeaseChanges.get(key) === next) paneLeaseChanges.delete(key);
  }).catch(() => {});
  return next;
}

function requestPaneControl(machineId: string, session: string, force = false): Promise<LeaseState> {
  const key = sessionKey(machineId, session);
  const epoch = paneLeaseEpochs.get(key);
  return changePaneLease(key, async () => {
    const here = () => paneLeaseEpochs.get(key) === epoch && paneControlIsHere(machineId, session);
    const connection = connections.get(machineId);
    if (!here() || !connection) throw new Error("Left the session before taking terminal control");
    const state = await connection.requestControl(session, force);
    if (!here()) throw new Error("Left the session while taking terminal control");
    leases.set(key, state);
    return state;
  });
}

function releasePaneControl(machineId: string, session: string): void {
  const key = sessionKey(machineId, session);
  paneLeaseEpochs.set(key, (paneLeaseEpochs.get(key) ?? 0) + 1);
  window.clearInterval(leaseHeartbeats.get(key));
  leaseHeartbeats.delete(key);
  window.clearTimeout(leaseExpiryTimers.get(key));
  leaseExpiryTimers.delete(key);
  controlLostToOutage.delete(key);
  controlTakenAfterRefusal.delete(key);
  const held = leases.get(key)?.held_by_me;
  const changing = paneLeaseChanges.has(key);
  leases.delete(key);
  const connection = connections.get(machineId);
  if (connection && (held || changing)) {
    void changePaneLease(key, () => connection.releaseLease(session)).catch(() => {});
  }
}

function releaseVisiblePaneControl(): void {
  if (selectedMachineId && selectedSession) releasePaneControl(selectedMachineId, selectedSession);
}
document.addEventListener("visibilitychange", () => { if (document.hidden) releaseVisiblePaneControl(); else renderConversationList(); });
window.addEventListener("pagehide", releaseVisiblePaneControl);

function startLeaseHeartbeat(machineId: string, session: string): void {
  const key = sessionKey(machineId, session);
  if (leaseHeartbeats.has(key) || !paneControlIsHere(machineId, session)) return;
  leaseHeartbeats.set(key, window.setInterval(async () => {
    if (!leases.get(key)?.held_by_me) return;
    try {
      const state = await requestPaneControl(machineId, session);
      leases.set(key, state);
    } catch {
      if (!paneControlIsHere(machineId, session)) return;
      invalidateMachineLeases(machineId);
      render();
    }
  }, 10_000));
}

const controlLostToOutage = new Set<string>();

function invalidateMachineLeases(machineId: string): void {
  for (const [key, timer] of leaseHeartbeats) {
    if (key.startsWith(`${machineId}:`)) { window.clearInterval(timer); leaseHeartbeats.delete(key); }
  }
  for (const [key, lease] of leases) {
    if (!key.startsWith(`${machineId}:`)) continue;
    if (lease.held_by_me) controlLostToOutage.add(key);
    leases.set(key, { ...lease, held_by_me: false, controller_label: undefined, controller_device_id: undefined });
  }
}

let toastTimer: number | undefined;

function placeToastClearOfBanner(output: HTMLElement): void {
  output.style.removeProperty("top");
  output.style.removeProperty("right");
  const visibleBox = (element: HTMLElement | null) => element?.getClientRects().length ? element.getBoundingClientRect() : undefined;
  const inThread = toastPlacementInThread(
    visibleBox(document.querySelector<HTMLElement>(".conversation-shell.thread-open .conversation-heading")),
    visibleBox(document.querySelector<HTMLElement>(".conversation-shell.thread-open .conversation-main")),
    document.documentElement.clientWidth,
  );
  if (inThread) { output.style.top = `${inThread.top}px`; output.style.right = `${inThread.right}px`; }
  const brandRow = visibleBox(document.querySelector<HTMLElement>(".conversation-shell:not(.thread-open) .conversation-list-top"));
  const belowBrand = toastTopClearOfBanner(parseFloat(getComputedStyle(output).top), output.getBoundingClientRect(), brandRow);
  if (belowBrand !== undefined) {
    const heading = visibleBox(document.querySelector<HTMLElement>(".conversation-shell:not(.thread-open) .conversation-list-title"));
    const action = visibleBox(document.querySelector<HTMLElement>(".conversation-shell:not(.thread-open) #compose-fab"))
      ?? visibleBox(document.querySelector<HTMLElement>(".conversation-shell:not(.thread-open) #hub-footer-badges"));
    const above = toastTopAboveAction(output.getBoundingClientRect(), action, heading);
    output.style.top = `${above ?? toastTopClearOfBanner(belowBrand, output.getBoundingClientRect(), heading) ?? belowBrand}px`;
  }
  const banner = document.querySelector<HTMLElement>(".terminal-disconnected-banner");
  const top = toastTopClearOfBanner(parseFloat(getComputedStyle(output).top), output.getBoundingClientRect(), banner?.getClientRects().length ? banner.getBoundingClientRect() : undefined);
  if (top !== undefined) output.style.top = `${top}px`;
}

let toastScope: { thread?: string; until?: () => boolean } | undefined;

function dismissToast(): void {
  const output = document.querySelector<HTMLElement>("#toast");
  if (toastTimer !== undefined) window.clearTimeout(toastTimer);
  toastTimer = undefined;
  toastScope = undefined;
  if (!output) return;
  output.classList.remove("visible");
  if (typeof output.hidePopover === "function" && output.matches(":popover-open")) output.hidePopover();
  output.replaceChildren();
  announce("");
}

function retireStaleToast(): void {
  if (!toastScope) return;
  const open = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
  if ((toastScope.thread !== undefined && toastScope.thread !== open) || toastScope.until?.()) dismissToast();
}

function seatToast(output: HTMLElement): void {
  const host = openModalDialog() ?? document.body;
  if (output.parentElement !== host) host.append(output);
  if (typeof output.showPopover === "function" && !output.matches(":popover-open")) output.showPopover();
}

function placeToast(output: HTMLElement): void {
  seatToast(output);
  if (openModalDialog()) { output.style.removeProperty("top"); output.style.removeProperty("right"); } else placeToastClearOfBanner(output);
}

function toast(message: string, scope?: { thread?: string; until?: () => boolean; failure?: boolean; action?: HTMLButtonElement }): void {
  let output = document.querySelector<HTMLElement>("#toast");
  if (!output) {
    const created = document.createElement("div");
    created.id = "toast";
    created.setAttribute("role", "status");
    created.setAttribute("aria-label", "Notice");
    created.setAttribute("aria-live", "off");
    created.setAttribute("popover", "manual");
    document.addEventListener("close", (event) => {
      if (!(event.target instanceof HTMLDialogElement) || !event.target.contains(created)) return;
      document.body.append(created);
      if (created.classList.contains("visible")) seatToast(created);
    }, true);
    output = created;
  }
  const failure = scope?.failure === true;
  output.replaceChildren(message);
  if (scope?.action) output.append(scope.action);
  if (failure) {
    const dismiss = document.createElement("button");
    dismiss.type = "button";
    dismiss.className = "toast-dismiss";
    dismiss.setAttribute("aria-label", "Dismiss notice");
    dismiss.onclick = dismissToast;
    output.append(dismiss);
  }
  output.classList.toggle("failure", failure);
  toastScope = scope;
  placeToast(output);
  output.classList.add("visible");
  announce(message, { assertive: failure, repeat: true });
  if (toastTimer !== undefined) window.clearTimeout(toastTimer);
  toastTimer = undefined;
  if (!failure) toastTimer = window.setTimeout(dismissToast, 3200);
}

let pairingRepairCommand: { status: string; command: string } | undefined;
function shownRepairCommand(): string | undefined {
  return pairingRepairCommand && pairingRepairCommand.status === pairingStatus ? pairingRepairCommand.command : undefined;
}

function pairDialogMarkup(): string {
  return renderPairDialogMarkup!({
    repairCommand: shownRepairCommand(),
    cleanupFailed: pairingCleanupFailed,
    cleanupContext: pairingCleanupContext,
    pendingPairing,
    draft: pairingDraft,
    status: pairingStatus,
    createInFlight: pairingCreateInFlight,
    exchangeInFlight: pairingExchangeInFlight,
    relayOrigin,
    pageOrigin: location.origin,
    countdown: shownPairingCountdown(),
  });
}

let messageDraft = "";
let messageDraftSelection = 0;
const conversationStorage = (() => { try { return window.localStorage; } catch { return undefined; } })();
const drafts = draftStore(conversationStorage);
const conversationDrafts: Map<string, Draft> = drafts.load();
const conversationPersistenceBlocked = new Set<string>();

const catalogCache = catalogCacheStore(conversationStorage);
const cachedCatalogs = new Set<string>();
let previewedSession: SessionSelection | undefined;

function showCachedCatalogs(): void {
  for (const id of machines.keys()) {
    if (sessions.has(id) || conversationPersistenceBlocked.has(id)) continue;
    const cached = catalogCache.load(id);
    if (!cached?.length) continue;
    sessions.set(id, cached.map((session) => ({ ...session, unreachable: true })));
    cachedCatalogs.add(id);
  }
  const target = restoreTarget;
  if (!target?.session || !cachedCatalogs.has(target.machineId)) return;
  if (!restorableSession(target, target.machineId, visibleSessions(target.machineId))) return;
  previewedSession = { machineId: target.machineId, session: target.session };
  commitSelection(previewedSession);
}

function attachPreviewedSession(machineId: string): void {
  const target = previewedSession;
  if (!target || target.machineId !== machineId) return;
  previewedSession = undefined;
  if (selectedMachineId !== target.machineId || selectedSession !== target.session || !target.session) return;
  if (visibleSessions(machineId).some((session) => session.name === target.session)) void attachSelectedSession(machineId, target.session);
}

function attachIncomingConversationPreviews(machineId: string, listed: readonly HubSession[]): void {
  const connection = connections.get(machineId);
  if (!connection) return;
  for (const session of listed) {
    if (session.last_activity !== "supervisor → Commander") continue;
    if (selectedMachineId === machineId && selectedSession === session.name) continue;
    const key = sessionKey(machineId, session.name);
    const page = conversationHistoryPages.get(key);
    const attachment = connection.attachSnapshot(session.name);
    if (page?.loaded || page?.requested || page?.unavailable || (attachment && attachment.phase !== "idle")) continue;
    void connection.attach(session.name);
  }
}

const arrivals = arrivalStore(conversationStorage);
const readMarkStorage = readMarkStore(conversationStorage);
const readMarks: Map<string, number> = readMarkStorage.load();
const storedArrivals: Map<string, Arrivals> = arrivals.load();
const persistedArrivals = new Map<string, string>();

function persistArrivals(): void {
  for (const [key, history] of conversationHistories) {
    if (conversationPersistenceBlocked.has(key.slice(0, key.indexOf(":")))) continue;
    const record = history.arrivalsRecord();
    const serialized = JSON.stringify(record);
    if (persistedArrivals.get(key) === serialized) continue;
    persistedArrivals.set(key, serialized);
    arrivals.save(key, record);
  }
}

const draftsNotKept = new Map<string, "too-long" | "not-saved">();

function paintDraftNote(): void {
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  const key = composer?.dataset.threadKey;
  applyDraftNote(document, (key && draftsNotKept.get(key)) || false);
}

function rememberDraft(key: string, draft: Draft | undefined): void {
  const pendingDraft = conversationDrafts.get(key);
  if (!draft?.text.trim() && pendingDraft?.id && savingStoppedDrafts.has(pendingDraft.id)) return;
  if (draft?.text.trim()) {
    const previous = conversationDrafts.get(key);
    const sameWords = previous?.text === draft.text;
    const machineId = key.slice(0, key.indexOf(":")), session = key.slice(key.indexOf(":") + 1);
    const binding = sessions.get(machineId)?.find(item => item.name === session);
    const birth = sameWords && previous ? previous.sessionStartedAt : draft.sessionStartedAt ?? binding?.started_at;
    const databaseId = sameWords && previous ? previous.databaseId : draft.databaseId ?? binding?.database_id;
    draft = { ...draft, databaseId, id: sameWords && previous?.id ? previous.id : crypto.randomUUID(), ...(birth === undefined ? {} : { sessionStartedAt: birth }) };
    conversationDrafts.set(key, draft);
  } else { draft = undefined; conversationDrafts.delete(key); }
  const machineId = key.slice(0, key.indexOf(":"));
  const saved = drafts.save(key, conversationPersistenceBlocked.has(machineId) ? undefined : draft);
  if (saved === "too-long" || saved === "not-saved") draftsNotKept.set(key, saved); else draftsNotKept.delete(key);
  paintDraftNote();
}

function clearConversation(key: string): void {
  for (const pane of [...conversationViews.keys()]) if (pane.startsWith(key + ":")) releaseThread(pane);
  conversationHistories.delete(key);
  conversationHistoryPages.delete(key);
  pendingThreadScopes.delete(key);
  persistedSends.delete(key);
  storedArrivals.delete(key);
  liveSendApprovals.delete(key);
  for (const held of heldSends.get(key) ?? []) { clearTimeout(held.expiry); heldSince.delete(held.clientRef); }
  heldSends.delete(key);
}

function purgeMachineConversations(machineId: string, options: { forgetInMemory: boolean }): void {
  conversationPersistenceBlocked.add(machineId);
  const machine = machines.get(machineId);
  if (machine) void sendJournal.purge(machineId, credentialFence(machine), notificationHeads(machineId)).catch(() => { showComposerStatus("Browser storage refused to remove this machine's saved conversation. Retry removal before using it again.", "error"); });
  purgeConversations(conversationStorage, machineId);
  for (const item of attention.filter(item => item.machineId === machineId && item.kind === "stopped_message")) {
    item.payload = undefined;
    item.headline = "Saved message cleared";
    item.detail = "The saved message was cleared when this machine's pairing was removed.";
    item.acknowledgedAt = new Date().toISOString();
    void attentionStore.put(item);
  }
  for (const key of [...storedSends.keys()]) if (key.startsWith(`${machineId}:`)) storedSends.delete(key);
  for (const key of [...storedArrivals.keys()]) if (key.startsWith(`${machineId}:`)) storedArrivals.delete(key);
  restoredMachines.delete(machineId);
  removals.delete(machineId);
  observedHeads.delete(machineId);
  if (options.forgetInMemory) {
    fleetCatalogUpdatedAt.delete(machineId);
    for (const key of [...conversationHistories.keys()]) if (key.startsWith(machineId + ":")) clearConversation(key);
    for (const key of [...conversationDrafts.keys()]) if (key.startsWith(`${machineId}:`)) conversationDrafts.delete(key);
    for (const key of [...draftsNotKept.keys()]) if (key.startsWith(`${machineId}:`)) draftsNotKept.delete(key);
  }
}

document.addEventListener("commander-viewer-updated", () => {
  const action = document.createElement("button");
  action.type = "button";
  action.className = "btn";
  action.textContent = "Reload";
  action.onclick = () => {
    if (reloadWouldLoseWords()) {
      toast("Commander is keeping this page open. Finish sending or save your draft and attachments before reloading.", { failure: true, action });
    } else location.reload();
  };
  toast(VIEWER_UPDATED, { failure: true, action });
});

function reloadWouldLoseWords(): boolean {
  rememberComposerDraft();
  return draftsNotKept.size > 0 || pendingSubmissions.size > 0 || acceptingUploads.size > 0 || !!composerUploads?.holdsFiles() || !everyDraftKept(conversationDrafts, drafts.load());
}

function rememberComposerDraft(): void {
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  if (composer?.dataset.threadKey) rememberDraft(composer.dataset.threadKey, { text: composer.value, caret: composer.selectionStart ?? composer.value.length });
}
function clearCommandDraft(key: string, original: string): void {
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  if (composer?.dataset.threadKey === key && composer.value === original) {
    composer.value = "";
    composer.dispatchEvent(new Event("input", { bubbles: true }));
  } else if (conversationDrafts.get(key)?.text === original) {
    rememberDraft(key, undefined);
  }
}
document.addEventListener("input", (event) => { if ((event.target as Element | null)?.id === "message-text") rememberComposerDraft(); });
function flushUsage(): Promise<void> {
  return usage.flushQueued(() => [...connections]
    .filter(([id]) => connectionStates.get(id)?.phase === "live")
    .map(([id, connection]) => ({ id, post: (entries) => connection.postUsage(entries) })));
}
window.setInterval(() => { void flushUsage(); }, 5 * 60_000);
window.setInterval(() => updateCrownCountdowns(document), 20_000);
window.addEventListener("pagehide", () => { void flushUsage(); });
window.addEventListener("pagehide", () => { rememberComposerDraft(); persistPendingSends(); persistArrivals(); });

function captureMessageDraft(): void {
  rememberComposerDraft();
  const key = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : "";
  const draft = conversationDrafts.get(key);
  messageDraft = draft?.id && savingStoppedDrafts.has(draft.id) ? "" : draft?.text ?? "";
  messageDraftSelection = draft?.caret ?? 0;
}

function restoreMessageDraft(): void {
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  if (!composer) return;
  composer.dataset.threadKey = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : "";
  composer.value = messageDraft;
  const caret = Math.min(messageDraftSelection, messageDraft.length);
  if (composer.selectionStart !== caret || composer.selectionEnd !== caret) composer.setSelectionRange(caret, caret);
  paintDraftNote();
}

/** A click made with a mouse (fine pointer). Browsers that do not report
 * `pointerType` on click fall back to the device's primary pointer. */
function finePointerClick(event: MouseEvent): boolean {
  const pointerType = (event as Partial<PointerEvent>).pointerType;
  if (pointerType) return pointerType === "mouse";
  return window.matchMedia("(pointer: fine)").matches;
}

type FocusTarget = () => HTMLElement | null | undefined;
const focusTargets = {
  composer: (() => document.querySelector<HTMLTextAreaElement>("#message-text")) as FocusTarget,
  thread: (() => document.querySelector<HTMLElement>(".conversation-reading.thread")) as FocusTarget,
  conversationBack: (() => document.querySelector<HTMLElement>("#conversation-back")) as FocusTarget,
};
function landFocus(targets: readonly FocusTarget[], options: { keep?: boolean; nextTask?: boolean; waitMs?: number; since?: Element | null } = {}): void {
  const deadline = Date.now() + (options.waitMs ?? 0);
  const initial = options.since !== undefined ? options.since : document.activeElement;
  let landed: Element | undefined;
  const attempt = (): void => {
    const active = document.activeElement;
    const held = active && active !== document.body && active.isConnected && !active.closest("dialog:not([open])");
    const onTarget = held && targets.some((target) => target() === active);
    if (landed && held && !onTarget) return;
    if (!landed && options.keep && held && active !== initial) return;
    if (!onTarget) {
      for (const target of targets) {
        const element = target();
        if (!element || !element.isConnected || element.getClientRects().length === 0) continue;
        element.focus();
        if (document.activeElement === element) { landed = element; break; }
      }
    }
    if (Date.now() < deadline) requestAnimationFrame(attempt);
  };
  if (options.nextTask) window.setTimeout(attempt, 0);
  else queueMicrotask(attempt);
}

function handFocusFromConnectionCard(grid: HTMLElement): void {
  const card = grid.querySelector<HTMLElement>(":scope > .empty:is(.terminal-state, .conversation-opening)");
  const active = document.activeElement;
  if (!card || !(active instanceof HTMLElement) || !card.contains(active)) return;
  landFocus([focusTargets.composer, focusTargets.thread], { keep: true, nextTask: true, waitMs: 2_000, since: active });
}

function touchActivation(event: MouseEvent | undefined): boolean {
  return Boolean(event && event.detail > 0 && !finePointerClick(event));
}

function landAfterOpen(opened: Promise<void>, event: MouseEvent | undefined): void {
  if (!touchActivation(event)) {
    if (event?.detail && phoneLayout()) {
      const key = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
      const before = document.activeElement;
      window.setTimeout(() => {
        if (!selectedMachineId || !selectedSession || sessionKey(selectedMachineId, selectedSession) !== key) return;
        if (document.activeElement === before || document.activeElement === document.body) focusJumpedComposer(opened);
      }, 0);
    } else focusJumpedComposer(opened);
    return;
  }
  landFocus([focusTargets.thread, focusTargets.conversationBack], { keep: true, nextTask: true, waitMs: 2_000 });
}

function focusJumpedComposer(opened: Promise<void>): void {
  const pickedFrom = document.activeElement;
  const machineId = selectedMachineId;
  const session = selectedSession;
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  composer?.focus({ preventScroll: true });
  if (composer && document.activeElement === composer) {
    const landed = composer.value;
    void opened.then(() => {
      if (selectedMachineId !== machineId || selectedSession !== session || !deferredRender.pending) return;
      const field = document.querySelector<HTMLTextAreaElement>("#message-text");
      if (!field || document.activeElement !== field || field.value !== landed) return;
      field.blur();
      deferredRender.focusLeft();
      document.querySelector<HTMLTextAreaElement>("#message-text")?.focus();
    });
    return;
  }
  void opened.then(() => {
    if (selectedMachineId !== machineId || selectedSession !== session) return;
    landFocus([focusTargets.composer, focusTargets.thread, focusTargets.conversationBack], { keep: true, waitMs: 1_500, since: pickedFrom });
  });
}

function syncSpeechComposer(): void {
  const mic = document.querySelector<HTMLButtonElement>("#message-mic");
  if (!mic) return;
  applyMicState(mic, { mode: speechCapability === undefined ? "checking" : speechCapability.mode === "typing" ? "typing" : "speech", listening: speechInputState === "listening", detail: speechInputDetail });
}

function createSpeechController(capability: SpeechInputCapability): SpeechDictationController {
  return new SpeechDictationController(capability, {
    read: () => document.querySelector<HTMLTextAreaElement>("#message-text")?.value ?? messageDraft,
    caret: () => document.querySelector<HTMLTextAreaElement>("#message-text")?.selectionStart ?? messageDraftSelection,
    write: (value, _interim, caret) => {
      messageDraft = value;
      messageDraftSelection = caret ?? value.length;
      messageDelivery = undefined;
      const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
      if (!composer) return;
      composer.value = value;
      fieldFeedback(composer).clear();
      composer.setSelectionRange(messageDraftSelection, messageDraftSelection);
      speechWroteThisRun = true;
      draftDictated = true;
      const delivery = document.querySelector<HTMLElement>("#message-delivery");
      if (delivery) delivery.hidden = true;
    },
    state: (next, detail = "") => {
      const wasListening = speechInputState === "listening";
      if (next === "listening" && !wasListening) speechWroteThisRun = false;
      speechInputState = next;
      speechInputDetail = detail;
      syncSpeechComposer();
      if (wasListening && next !== "listening" && speechWroteThisRun) {
        speechWroteThisRun = false;
        const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
        if (composer && focusAfterDictation(window)) {
          composer.focus({ preventScroll: true });
          composer.setSelectionRange(messageDraftSelection, messageDraftSelection);
        }
      }
    },
    permissionDenied: () => {
      speechCapability = { mode: "typing", language: capability.language };
      speechController = undefined;
      speechInputState = "idle";
      speechInputDetail = "Mic permission was not granted. Type your message instead.";
      syncSpeechComposer();
    },
  });
}

function bindSpeechComposer(): void {
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  const keyboard = document.querySelector<HTMLButtonElement>("#message-keyboard");
  const mic = document.querySelector<HTMLButtonElement>("#message-mic");
  if (!composer || !keyboard || !mic) return;
  const form = composer.form!;
  fieldFeedback(composer, form.querySelector(".composer-actions")!);
  bindForm(form, () => { void submitSupervisorMessage(); });
  const uploadThread = composer.dataset.threadKey;
  if (uploadThread) {
    const root = composer.closest<HTMLElement>(".message")!;
    composerUploads?.draftFor(uploadThread).bind(root);
    const accept = (files: File[], text?: string) => {
      if (pendingSubmissions.has(uploadThread)) { showComposerStatus("Wait for this send before attaching another file.", "info"); return; }
      const accepted = (acceptingUploads.get(uploadThread) ?? Promise.resolve()).then(loadComposerUploads).then(module => {
        const draft = module.draftFor(uploadThread);
        if (root.isConnected) draft.bind(root);
        if (files.length) draft.add(files); else if (text) draft.addText(text);
      }).catch(() => showComposerStatus("Couldn't open attachments. Your paste was not added; try again.", "error"));
      acceptingUploads.set(uploadThread, accepted);
      void accepted.finally(() => { if (acceptingUploads.get(uploadThread) === accepted) acceptingUploads.delete(uploadThread); });
    };
    const picker = root.querySelector<HTMLInputElement>("#message-files")!;
    root.querySelector<HTMLButtonElement>("#message-attach")!.onclick = () => picker.click();
    picker.onchange = () => { accept([...picker.files ?? []]); picker.value = ""; };
    composer.onpaste = event => {
      const files = [...event.clipboardData?.files ?? []];
      const text = event.clipboardData?.getData("text/plain") ?? "";
      if (files.length || text.length > 12_000) { event.preventDefault(); accept(files, text); }
    };
    root.ondragover = event => { if (event.dataTransfer?.types.includes("Files")) event.preventDefault(); };
    root.ondrop = event => { if (event.dataTransfer?.files.length) { event.preventDefault(); accept([...event.dataTransfer.files]); } };
  }
  composer.oninput = () => {
    if (composer.value.startsWith("/")) bindSlashCommands(composer);
    messageDraft = composer.value;
    if (!composer.value.trim()) editingRefused = undefined;
    messageDraftSelection = composer.selectionStart ?? composer.value.length;
    messageDelivery = undefined;
    const delivery = document.querySelector<HTMLElement>("#message-delivery");
    if (delivery) delivery.hidden = true;
  };
  composer.onkeydown = (event) => {
    if (event.defaultPrevented || !sendsOnEnter(event)) return;
    event.preventDefault();
    form.requestSubmit();
  };
  keyboard.onclick = () => composer.focus();
  composer.onfocus = () => {
    for (const view of selectedConversationViews()) view.followTail();
    syncComposing();
  };
  composer.onblur = () => { window.setTimeout(syncComposing, COMPOSING_BLUR_MS); };
  mic.onclick = () => speechController?.toggle();
  const emojiTrigger = document.querySelector<HTMLButtonElement>("#message-emoji");
  if (emojiTrigger) bindEmojiComposer(composer, emojiTrigger);
  if (composer.value.startsWith("/") || (uploadThread && supervisorCommands.get(uploadThread)?.intent)) bindSlashCommands(composer);
  bindComposerHistory(composer, thread => conversationHistories.get(thread));
  syncSpeechComposer();
  if (speechDetectionStarted) return;
  speechDetectionStarted = true;
  void detectSpeechInput().then((capability) => {
    speechCapability = capability;
    speechController = capability.mode === "typing" ? undefined : createSpeechController(capability);
    syncSpeechComposer();
  });
}

const COMPOSE_COLLAPSE_MEDIA_QUERY = `${PHONE_MEDIA_QUERY}, (pointer: coarse)`;
const COMPOSING_BLUR_MS = 150;
function syncComposing(): void {
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  const focused = composer !== null && composer.isConnected && document.activeElement === composer;
  const small = window.matchMedia(COMPOSE_COLLAPSE_MEDIA_QUERY).matches || keyboardViewportHeight(window.innerHeight, window.visualViewport) !== undefined;
  const selected = new Set(selectedConversationViews());
  for (const view of conversationViews.values()) view.setComposing(focused && small && selected.has(view));
}
function selectedConversationViews(): ConversationView[] {
  if (!selectedMachineId || !selectedSession) return [];
  const thread = sessionKey(selectedMachineId, selectedSession);
  return [...conversationViews].filter(([key]) => key === thread || key.startsWith(`${thread}:`)).map(([, view]) => view);
}

function showComposerStatus(text: string, tone: "info" | "error", transport = false): void {
  messageStatus = { session: selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined, text, tone, ...(transport ? { transport } : {}) };
  messageDelivery = undefined;
  const delivery = document.querySelector<HTMLElement>("#message-delivery");
  if (delivery) delivery.hidden = true;
  const status = document.querySelector<HTMLElement>("#message-status");
  if (!status) return;
  status.hidden = false;
  status.textContent = text;
  status.classList.toggle("error", tone === "error");
}

function clearTransportStatus(key: string): void {
  if (messageStatus?.transport && messageStatus.session === key) clearComposerStatus();
}

function clearComposerStatus(): void {
  messageStatus = undefined;
  const status = document.querySelector<HTMLElement>("#message-status");
  if (!status) return;
  status.hidden = true;
  status.textContent = "";
  status.classList.remove("error");
}

function supervisorSendContext(text: string): Parameters<typeof planSupervisorSend>[0] {
  const machine = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  const lease = machine && selectedSession ? leases.get(sessionKey(machine.id, selectedSession)) : undefined;
  const session = machine && selectedSession ? sessions.get(machine.id)?.find((item) => item.name === selectedSession) : undefined;
  return {
    text,
    ended: Boolean(session?.ended),
    machineLabel: machine?.label,
    session: selectedSession,
    supervisor: supervisorTarget(session),
    daemonAttach: machine ? machineInfo.get(machine.id)?.capabilities.includes("daemon_attach") : undefined,
    scopes: machine?.scopes ?? [],
    leaseHeldByMe: lease?.held_by_me === true,
    leaseControllerLabel: lease?.held_by_me ? undefined : lease?.controller_label,
  };
}

const controlTakenAfterRefusal = new Set<string>();
function noteControlTaken(machineId: string, session: string): void {
  const key = sessionKey(machineId, session);
  if (leases.get(key)?.held_by_me) controlTakenAfterRefusal.add(key); else controlTakenAfterRefusal.delete(key);
}

async function restorePaneControl(machine: StoredMachine, session: string, force = false): Promise<boolean> {
  try {
    await requestPaneControl(machine.id, session, force);
  } catch {
    return false;
  }
  await loadLease(machine.id, session);
  noteControlTaken(machine.id, session);
  return leases.get(sessionKey(machine.id, session))?.held_by_me === true;
}

async function takeControlForInterrupt(machine: StoredMachine, session: string, force = false): Promise<{ taken: boolean; holder?: string }> {
  const key = sessionKey(machine.id, session);
  try {
    await requestPaneControl(machine.id, session, force);
  } catch (error) {
    if (force || !(error instanceof HubRequestError) || error.status !== 409) return { taken: false };
    await loadLease(machine.id, session);
    const lease = leases.get(key);
    const holder = lease && !lease.held_by_me ? lease.controller_label ?? undefined : undefined;
    if (!holder || !machine.scopes.includes("hub-admin")) return { taken: false, holder };
    try {
      await requestPaneControl(machine.id, session, true);
    } catch {
      return { taken: false, holder };
    }
    await loadLease(machine.id, session);
    noteControlTaken(machine.id, session);
    return { taken: leases.get(key)?.held_by_me === true, holder };
  }
  await loadLease(machine.id, session);
  noteControlTaken(machine.id, session);
  return { taken: leases.get(key)?.held_by_me === true };
}

async function takeControlForRefused(machineId: string, session: string): Promise<void> {
  const machine = machines.get(machineId);
  const key = sessionKey(machineId, session);
  if (!machine || pendingSubmissions.has(key)) return;
  const stillHere = () => selectedMachineId === machineId && selectedSession === session;
  const pressed = document.activeElement instanceof HTMLElement && document.activeElement.closest(".conversation-reading.thread") ? document.activeElement : null;
  const before = leases.get(key);
  const force = Boolean(before?.controller_label && !before.held_by_me && machine.scopes.includes("hub-admin"));
  pendingSubmissions.add(key);
  try {
    showComposerStatus("Taking control of this session…", "info");
    let requested = true;
    try {
      await requestPaneControl(machineId, session, force);
    } catch {
      requested = false;
    }
    await loadLease(machineId, session);
    if (requested) noteControlTaken(machineId, session);
    updateConversationViews();
    if (!stillHere()) return;
    const after = leases.get(key);
    if (requested && after?.held_by_me) {
      clearComposerStatus();
      return;
    }
    showComposerStatus(after?.controller_label && !after.held_by_me
      ? REFUSED_SEE_ABOVE
      : "Could not take control of this session. Check that it is live, then take control again.", "error");
  } finally {
    pendingSubmissions.delete(key);
    if (pressed && stillHere()) landFocus([messageControl(pressed), focusTargets.thread], { keep: true, nextTask: true, waitMs: 1_000, since: pressed });
  }
}

function messageControl(pressed: HTMLElement): FocusTarget {
  const bubbleKey = pressed.closest<HTMLElement>("[data-key]")?.dataset.key;
  const kind = pressed.className;
  return () => {
    if (pressed.isConnected && pressed.getClientRects().length > 0) return pressed;
    const bubble = bubbleKey ? [...document.querySelectorAll<HTMLElement>(".conversation-reading.thread [data-key]")].find((node) => node.dataset.key === bubbleKey) : undefined;
    if (!bubble) return null;
    return [...bubble.querySelectorAll<HTMLElement>("button")].find((button) => button.className === kind)
      ?? bubble.querySelector<HTMLElement>(".conversation-take-control, .conversation-retry");
  };
}

const receiptChecks = new Map<string, ReturnType<typeof setTimeout>>();
function scheduleReceiptCheck(key: string): void {
  const pending = receiptChecks.get(key);
  if (pending !== undefined) clearTimeout(pending);
  receiptChecks.delete(key);
  const history = conversationHistories.get(key);
  const deadline = history?.nextReceiptCheck(Date.now());
  const cue = history?.nextConfirmCue(Date.now());
  const wait = deadline === undefined ? cue : cue === undefined ? deadline : Math.min(deadline, cue);
  if (!history || wait === undefined) return;
  receiptChecks.set(key, setTimeout(() => {
    receiptChecks.delete(key);
    const changed = history.unconfirmSilent(Date.now());
    if (changed.length) {
      if (messageDelivery?.session === key && changed.includes(messageDelivery.clientRef)) {
        messageDelivery = undefined;
        document.querySelector<HTMLElement>("#message-delivery")?.setAttribute("hidden", "");
      }
      updateConversationViews(); renderConversationList();
    } else updateConversationViews();
    scheduleReceiptCheck(key);
  }, wait));
}

type HeldSend = { clientRef: string; supervisor: string; text: string; replyTo?: number; expiry: ReturnType<typeof setTimeout> };
const heldSends = new Map<string, HeldSend[]>();
const liveSendApprovals = new Map<string, Set<string>>();
const flushingHeldSends = new HeldSendFlushes();
const HELD_SEND_MS = 120_000;

function machineWillReconnect(machineId: string): boolean {
  const snapshot = connections.get(machineId)?.snapshot();
  return snapshot !== undefined && snapshot.phase !== "idle" && !snapshot.authFailure && !snapshot.fatal;
}

function sessionIsUp(machineId: string, session: string): boolean {
  if (sessions.get(machineId)?.find((item) => item.name === session)?.ended) return false;
  return attachStates.get(sessionKey(machineId, session))?.phase === "live" && connections.get(machineId)?.canDeliver(session) === true;
}

function holdSupervisorMessage(machine: StoredMachine, session: string, clientRef: string, supervisor: string, text: string, replyTo?: number, birth?: string): void {
  const key = sessionKey(machine.id, session);
  conversationHistory(key).hold(clientRef, supervisor, text, Date.now(), replyTo, session, birth);
  queueHeldSend(machine, key, clientRef, supervisor, text, replyTo, HELD_SEND_MS);
}

const heldSince = new Map<string, number>();

function reholdRefusedSend(machine: StoredMachine, session: string, clientRef: string): boolean {
  const key = sessionKey(machine.id, session);
  const history = conversationHistory(key);
  const send = history.rehold(clientRef);
  if (!send) return false;
  const now = Date.now();
  const first = heldSince.get(clientRef) ?? now;
  heldSince.set(clientRef, first);
  const remaining = HELD_SEND_MS - (now - first);
  if (remaining <= 0) {
    expireHeldSend(machine, key, clientRef);
    return true;
  }
  queueHeldSend(machine, key, clientRef, send.target, send.text, send.replyTo, remaining);
  return true;
}

function expireHeldSend(machine: StoredMachine, key: string, clientRef: string): void {
  heldSince.delete(clientRef);
  conversationHistory(key).reject(clientRef, outageRefusal(machine.label));
  if (!heldSends.get(key)?.length && messageStatus?.transport && messageStatus.session === key) showComposerStatus(REFUSED_SEE_ABOVE, "error");
}

function queueHeldSend(machine: StoredMachine, key: string, clientRef: string, supervisor: string, text: string, replyTo: number | undefined, expiresInMs: number): void {
  if (heldSends.get(key)?.some((held) => held.clientRef === clientRef)) return;
  heldSince.set(clientRef, heldSince.get(clientRef) ?? Date.now());
  const expiry = setTimeout(() => {
    const queue = heldSends.get(key) ?? [];
    const index = queue.findIndex((held) => held.clientRef === clientRef);
    if (index < 0) return;
    queue.splice(index, 1);
    if (queue.length === 0) heldSends.delete(key);
    expireHeldSend(machine, key, clientRef);
    updateConversationViews(); renderConversationList();
  }, expiresInMs);
  const queue = heldSends.get(key) ?? [];
  queue.push({ clientRef, supervisor, text, replyTo, expiry });
  heldSends.set(key, queue);
}

const sendStore = pendingSendStore(conversationStorage);
const storedSends: Map<string, PendingSend[]> = sendStore.load();
const persistedSends = new Map<string, PendingSend[]>();
const pendingThreadScopes = new Map<string, string>();
const restoredMachines = new Map<string, Promise<void>>();
let journalWrites = Promise.resolve();
const removals = new Map<string, Record<string, number>>();
const observedHeads = new Map<string, Record<string, number>>();
async function loadRemovals(hub: string): Promise<void> {
  removals.delete(hub);
  try { removals.set(hub, await sendJournal.removedThrough(hub)); }
  catch { toast("Could not read saved conversation settings. Reload to retry before viewing messages.", { failure: true }); }
}
function deliveryScope(machine: StoredMachine, session: string): DeliveryScope {
  const binding = sessions.get(machine.id)?.find(item => item.name === session);
  const scope = makeDeliveryScope(machine, session, binding?.database_id);
  if (binding) {
    const { name, supervisor, project_dir, started_at, liveness } = binding;
    scope.preview = { name, supervisor, project_dir, started_at, liveness, workers: [] };
  }
  return scope;
}
function currentScope(machine: StoredMachine, scope: DeliveryScope): boolean {
  return machines.get(machine.id) === machine && removals.has(machine.id) && !conversationPersistenceBlocked.has(machine.id)
    && scopeKey(scope) === scopeKey(deliveryScope(machine, scope.session));
}
function observeNotification(hub: string, database: string, id: number): void {
  if (!Number.isSafeInteger(id) || id <= 0) return;
  const heads = observedHeads.get(hub) ?? Object.create(null);
  heads[database] = Math.max(heads[database] ?? 0, id);
  observedHeads.set(hub, heads);
}
function admitNotification(machine: StoredMachine, database: string, id: number): boolean {
  if (machines.get(machine.id) !== machine || conversationPersistenceBlocked.has(machine.id)) return false;
  observeNotification(machine.id, database, id);
  const floors = removals.get(machine.id);
  return !!floors && id > (floors[database] ?? 0);
}
function notificationHeads(id: string): Record<string, number> {
  for (const item of sessions.get(id) ?? []) observeNotification(id, item.database_id ?? item.name, item.notification_head ?? 0);
  return observedHeads.get(id) ?? {};
}
const sendJournal = new CommanderJournal(window.indexedDB, async (scope: DeliveryScope) => {
  if (!removals.has(scope.hub) || conversationPersistenceBlocked.has(scope.hub)) return undefined;
  const snapshot = await catalog.snapshot();
  const machine = snapshot.machines.find((item) => item.id === scope.hub && item.baseUrl === scope.baseUrl && item.deviceId === scope.device);
  return machine && scopeKey(scope) === scopeKey(deliveryScope(machine, scope.session)) ? credentialFence(machine) : undefined;
});
let journalSync = Promise.resolve();
sendJournal.onChange = () => { for (const machine of machines.values()) syncJournal(machine); };
function syncJournal(machine: StoredMachine): void {
  journalSync = journalSync.then(async () => {
    await journalWrites;
    await restoredMachines.get(machine.id);
    await hydrateJournal(machine);
    updateConversationViews(); renderConversationList();
    for (const session of sessions.get(machine.id) ?? []) if (sessionIsUp(machine.id, session.name)) void flushHeldSends(machine, session.name);
  }).catch(() => { showComposerStatus("Browser storage could not restore kept messages. Retry before sending.", "error"); });
}

async function hydrateJournal(machine: StoredMachine): Promise<void> {
  const active = () => machines.get(machine.id) === machine && removals.has(machine.id) && !conversationPersistenceBlocked.has(machine.id);
  if (!active()) return;
  for (const scope of await sendJournal.scopes(machine)) {
    const snapshot = await sendJournal.read(scope);
    if (!active()) return;
    const key = sessionKey(machine.id, scope.session);
    const listed = sessions.get(machine.id) ?? [];
    const binding = listed.find(item => item.name === scope.session);
    // The catalog cache is optional. Preview only the latest journal scope for
    // a name, and defer to a live catalog as soon as one has arrived.
    if (!binding && !fleetCatalogUpdatedAt.has(machine.id)) {
      const preview = validCachedSession(scope.preview);
      sessions.set(machine.id, [...listed, {
        supervisor: "supervisor", workers: [], liveness: "live", ...preview,
        name: scope.session, database_id: scope.database_id, unreachable: true,
      }]);
      cachedCatalogs.add(machine.id);
      showCachedCatalogs();
      render();
    }
    if (!currentScope(machine, scope)) {
      // A worker host ends the supervisor session without leaving a binding.
      if (fleetCatalogUpdatedAt.has(machine.id) && (binding || connections.get(machine.id)?.isSessionEnded(scope.session))) {
        for (const send of snapshot.sends) if (send.state === "held") {
          await saveStoppedSend(machine, scope.session, send);
          await sendJournal.cancel(scope, send.id);
        }
      }
      continue;
    }
    pendingThreadScopes.set(key, scopeKey(scope));
    persistedSends.set(key, snapshot.sends);
    const history = conversationHistory(key, scope.session);
    const current = new Map(snapshot.sends.map(send => [send.id, send]));
    const queue = heldSends.get(key) ?? [];
    for (const held of [...queue]) if (current.get(held.clientRef)?.state !== "held") {
      clearTimeout(held.expiry); queue.splice(queue.indexOf(held), 1);
    }
    if (!queue.length) heldSends.delete(key);
    settleHeldComposerStatus(machine.id, scope.session);
    for (const row of snapshot.replies) {
      if (isOperatorNotice(row.reply) || !admitNotification(machine, scope.database_id, row.reply.notification_id)) continue;
      history.hydrateKeptReply({ ...row.reply, device_persisted: true, at: new Date(row.persistedAt).toISOString(), session: scope.session });
    }
    for (const held of history.synchronizePending(snapshot.sends, Date.now(), snapshot.receipts)) {
      const since = held.heldAt ?? held.at;
      heldSince.set(held.id, since);
      const remaining = HELD_SEND_MS - (Date.now() - since);
      if (remaining <= 0) expireHeldSend(machine, key, held.id);
      else queueHeldSend(machine, key, held.id, held.target, held.text, held.replyTo, remaining);
    }
    scheduleReceiptCheck(key);
  }
}

const readmittedCredentials = new Set<string>();
function readmitCredential(machine: StoredMachine): void {
  const fence = credentialFence(machine), key = JSON.stringify([machine.id, fence.credentialId, fence.generation]);
  if (readmittedCredentials.has(key)) return;
  readmittedCredentials.add(key);
  void sendJournal.readmit(deliveryScope(machine, "readmit"), fence).then((cleared) => { if (cleared) sendJournal.onChange?.(); });
}

const QUEUE_FULL = "Too many messages in this conversation are still unsent or unconfirmed, so this one was not sent. Wait for one to be delivered, cancel a waiting one, or retry, edit or dismiss one that was not sent or confirmed.";
const LEGACY_NOT_MOVED = "Browser storage could not move your earlier unsent messages. They are still saved; send again or reload to retry.";
function journalRefusal(result: Exclude<JournalWrite, "kept">, machine: StoredMachine): string {
  if (result === "full") return QUEUE_FULL;
  if (result === "too-long") return "This message is too long to keep in browser storage. Edit it before sending.";
  if (result === "blocked") return `${pairingRefusal(machine.label)} This browser stopped keeping its messages when the pairing was refused; re-pair, then send it.`;
  const reason = sendJournal.storageFailure ? ` (${sendJournal.storageFailure})` : "";
  return `Browser storage could not keep this message${reason}. It has not been sent; keep this page open and retry.`;
}

function persistPendingSends(): Promise<void> {
  for (const [key, history] of conversationHistories) {
    if (storedSends.has(key)) continue;
    const separator = key.indexOf(":");
    const machine = machines.get(key.slice(0, separator));
    if (!machine || conversationPersistenceBlocked.has(machine.id)) continue;
    const session = key.slice(separator + 1);
    const scope = deliveryScope(machine, session);
    if (pendingThreadScopes.has(key) && pendingThreadScopes.get(key) !== scopeKey(scope)) continue;
    const after = history.pendingSends().map((send) => send.state === "held" ? { ...send, heldAt: heldSince.get(send.id) ?? send.at } : send);
    journalWrites = journalWrites.then(async () => {
      if (!currentScope(machine, scope)) return;
      const before = persistedSends.get(key) ?? [];
      for (const event of history.events) {
        if (event.kind !== "send" || event.value.notificationId === undefined || !before.some(send => send.id === event.value.id)) continue;
        await sendJournal.acknowledge(scope, {
          client_ref: event.value.id, notification_id: event.value.notificationId,
          target: event.value.target, stamped: event.value.stamped ?? false,
          ...(event.value.deviceLabel === undefined ? {} : { device_label: event.value.deviceLabel }),
        }, credentialFence(machine));
      }
      if (JSON.stringify(before) === JSON.stringify(after)) return;
      const result = await sendJournal.reconcile(scope, before, after, credentialFence(machine));
      if (!currentScope(machine, scope)) return;
      if (result === "kept") persistedSends.set(key, after);
      else if (selectedMachineId === machine.id && selectedSession === session) showComposerStatus(journalRefusal(result, machine), "error");
    }).catch(() => {  });
  }
  return journalWrites;
}

function restoreStoredSends(machine: StoredMachine): void {
  if (!removals.has(machine.id) || restoredMachines.has(machine.id)) return;
  const restore = (async () => {
    let refused: Exclude<JournalWrite, "kept"> | undefined;
    for (const [key, sends] of [...storedSends]) {
      if (!key.startsWith(`${machine.id}:`) || conversationPersistenceBlocked.has(machine.id)) continue;
      const session = key.slice(machine.id.length + 1);
      const result = await sendJournal.importLegacy(deliveryScope(machine, session), sends, credentialFence(machine));
      if (result !== "kept") { refused = result; continue; }
      sendStore.save(key, []);
      storedSends.delete(key);
    }
    if (refused) {
      // The originals are still in the old store. The next send or reload retries the move.
      restoredMachines.delete(machine.id);
      showComposerStatus(refused === "blocked" ? journalRefusal(refused, machine)
        : LEGACY_NOT_MOVED, "error");
    } else if (messageStatus?.text === LEGACY_NOT_MOVED) clearComposerStatus();
    await hydrateJournal(machine);
  })().catch(() => { showComposerStatus("Browser storage could not restore kept messages. Retry before sending.", "error"); });
  restoredMachines.set(machine.id, restore);
  void restore.then(() => {
    settleSendsForStoppedSessions(machine, sessions.get(machine.id) ?? []);
    updateConversationViews(); renderConversationList();
    for (const session of sessions.get(machine.id) ?? []) if (sessionIsUp(machine.id, session.name)) void flushHeldSends(machine, session.name);
  });
}

type DeviceReplyWrite = { scope: DeliveryScope; machine: StoredMachine; session: string; reply: OperatorReply; fence: CredentialFence; done: () => void };
const deviceReplyWrites: DeviceReplyWrite[] = [];
let writingDeviceReplies = false;

async function persistDeviceReply(machine: StoredMachine, session: string, reply: OperatorReply, frameFence?: CredentialFence): Promise<void> {
  if (isOperatorNotice(reply)) return;
  return new Promise(resolve => {
    deviceReplyWrites.push({ scope: deliveryScope(machine, session), machine, session, reply, fence: frameFence ?? credentialFence(machine), done: resolve });
    if (!writingDeviceReplies) {
      writingDeviceReplies = true;
      queueMicrotask(() => { void flushDeviceReplyWrites(); });
    }
  });
}

async function flushDeviceReplyWrites(): Promise<void> {
  try {
    while (deviceReplyWrites.length) {
      const writes = deviceReplyWrites.splice(0, REPLY_WRITE_BATCH);
      const saved = await Promise.all(writes.map(({ scope, reply, fence }) =>
        sendJournal.persistReply(scope, reply, fence).catch(() => false)));
      const snapshot = saved.some(Boolean) ? await catalog.snapshot().catch(() => undefined) : undefined;
      writes.forEach(({ scope, machine, session, reply, fence, done }, index) => {
        try {
          if (!currentScope(machine, scope)) return;
          if (!saved[index]) { markReplyNotKept(machine, session, reply); return; }
          const current = snapshot?.machines.find(item => item.id === machine.id && item.deviceId === machine.deviceId && item.baseUrl === machine.baseUrl);
          if (!current || current.credentialId !== fence.credentialId || credentialFence(current).generation !== fence.generation || conversationPersistenceBlocked.has(machine.id)) return;
          conversationHistory(sessionKey(machine.id, session)).markReplyPersisted(reply.notification_id);
          connections.get(machine.id)?.send(session, { OperatorReplyPersisted: { notification_id: reply.notification_id, device_id: "" } });
        } catch {  }
        finally { done(); }
      });
      try { scheduleReplyPresentation(); } catch {  }
    }
  } finally { writingDeviceReplies = false; }
}

function markReplyNotKept(machine: StoredMachine, session: string, reply: OperatorReply): void {
  conversationHistory(sessionKey(machine.id, session)).markReplyStoreFailed(reply.notification_id);
}

async function cancelWaitingMessage(machineId: string, session: string, id: string): Promise<void> {
  const machine = machines.get(machineId);
  if (!machine) return;
  try {
    await journalWrites;
    if (!await sendJournal.cancel(deliveryScope(machine, session), id)) {
      showComposerStatus("This message may already have been sent. Wait for its receipt before retrying.", "info");
      return;
    }
    const key = sessionKey(machineId, session);
    const queue = heldSends.get(key) ?? [];
    for (const held of [...queue]) if (held.clientRef === id) { clearTimeout(held.expiry); queue.splice(queue.indexOf(held), 1); }
    if (!queue.length) heldSends.delete(key);
    heldSince.delete(id);
    conversationHistory(key).reject(id, "Cancelled — not sent.");
    conversationHistory(key).discardRefused(id);
    updateConversationViews(); renderConversationList();
    showComposerStatus("Waiting message cancelled. It was not sent.", "info");
    document.querySelector<HTMLElement>("#message-text")?.focus({ preventScroll: true });
  } catch { showComposerStatus("Browser storage could not cancel this waiting message. Keep this page open and retry.", "error"); }
}

function heldSendStatus(machineId: string, session: string): string {
  const label = machines.get(machineId)?.label ?? "the machine";
  const machine = connectionStates.get(machineId);
  const after = "Your message will go out by itself if it reconnects within 2 minutes after Send. After that, use Edit or Retry.";
  if (machine?.phase === "live" && (machine.degraded || connections.get(machineId)?.holdsMessages())) return `${unsteadyBanner(label)} ${after}`;
  if (sessionOnlyDrop(machineId, session)) return `${conversationLabel(machineId, session)} on ${label} is reconnecting. ${after}`;
  return `${lostConnectionBanner(label, false)} ${after}`;
}

function settleHeldComposerStatus(machineId: string, session: string, live = false): void {
  const key = sessionKey(machineId, session);
  if (!messageStatus?.held || messageStatus.session !== key) return;
  if (live || !heldSends.get(key)?.length) {
    clearComposerStatus();
    return;
  }
  if (selectedMachineId === machineId && selectedSession === session && heldSendStatus(machineId, session) !== messageStatus.text) showHeldSendStatus(machineId, session);
}

function showHeldSendStatus(machineId: string, session: string): void {
  showComposerStatus(heldSendStatus(machineId, session), "info", true);
  if (messageStatus) messageStatus.held = true;
}

function settleSendsForPairingLoss(machine: StoredMachine): void {
  const prefix = `${machine.id}:`;
  let changed = false;
  for (const [key, queue] of [...heldSends]) {
    if (!key.startsWith(prefix)) continue;
    heldSends.delete(key);
    for (const held of queue) {
      clearTimeout(held.expiry);
      heldSince.delete(held.clientRef);
      changed = conversationHistory(key).reject(held.clientRef, pairingRefusal(machine.label)) || changed;
    }
  }
  for (const [key, history] of conversationHistories) {
    if (!key.startsWith(prefix)) continue;
    const unconfirmed = history.unconfirmInFlight(Date.now());
    if (unconfirmed.length) changed = true;
    if (messageDelivery?.session === key && unconfirmed.includes(messageDelivery.clientRef)) {
      messageDelivery = undefined;
      document.querySelector<HTMLElement>("#message-delivery")?.setAttribute("hidden", "");
    }
  }
  if (messageStatus?.held && messageStatus.session?.startsWith(prefix)) {
    if (selectedMachineId && selectedSession && messageStatus.session === sessionKey(selectedMachineId, selectedSession)) showComposerStatus(REFUSED_SEE_ABOVE, "error");
    else messageStatus = undefined;
  }
  if (changed) { updateConversationViews(); renderConversationList(); }
}

async function saveStoppedSend(machine: StoredMachine, session: string, send: PendingSend): Promise<void> {
  const fingerprint = `${machine.id}:stopped-send:${send.id}`;
  const existing = attention.find(item => item.fingerprint === fingerprint);
  if (existing) { await attentionStore.put(existing); return; }
  await addAttention(machine, undefined, "stopped_message", {
    headline: "Waiting message not sent",
    detail: "The session stopped. Your message is saved in Details; copy it to send to a running supervisor.",
    severity: "critical", action: "none", payload: { session, message: send.text }, fingerprint,
  });
}

function settleSendsForStoppedSessions(machine: StoredMachine, listed: readonly HubSession[], replaced = new Set<string>()): void {
  const destinations = new Map(listed.map(item => [item.name, item]));
  const retired = (key: string, birth?: string, databaseId?: string) => {
    const name = key.slice(machine.id.length + 1);
    const destination = destinations.get(name);
    if (!destination) return connections.get(machine.id)?.isSessionEnded(name) ?? false;
    return replaced.has(name) || sessionStopped(destination)
      || (databaseId !== undefined && destination.database_id !== undefined && databaseId !== destination.database_id)
      || (destination.started_at !== undefined && birth !== undefined && birth !== destination.started_at);
  };
  rememberComposerDraft();
  for (const [key, draft] of conversationDrafts) {
    if (!key.startsWith(`${machine.id}:`) || !retired(key, draft.sessionStartedAt, draft.databaseId) || !draft.text.trim()) continue;
    if (!draft.id) rememberDraft(key, draft);
    void saveStoppedDraft(machine, key, conversationDrafts.get(key)!);
  }
  let unsent = 0;
  for (const [key, history] of conversationHistories) {
    if (!key.startsWith(`${machine.id}:`)) continue;
    const retiredIds = new Set<string>();
    for (const send of history.pendingSends()) {
      if (!retired(key, send.sessionStartedAt) || (send.state !== "held" && send.state !== "sending")) continue;
      retiredIds.add(send.id);
      liveSendApprovals.get(key)?.delete(send.id);
      const queue = heldSends.get(key);
      const held = queue?.find(item => item.clientRef === send.id);
      if (held) { clearTimeout(held.expiry); heldSince.delete(held.clientRef); queue!.splice(queue!.indexOf(held), 1); }
      if (!queue?.length) heldSends.delete(key);
      if (send.state === "held" && history.reject(send.id, "This session stopped. This message was not sent.")) {
        unsent++;
        void saveStoppedSend(machine, key.slice(machine.id.length + 1), send);
      }
    }
    if (!retiredIds.size) continue;
    history.unconfirmInFlight(Date.now(), retiredIds);
    if (messageDelivery?.session === key && retiredIds.has(messageDelivery.clientRef)) messageDelivery = undefined;
    if (messageStatus?.session === key && !heldSends.get(key)?.length) messageStatus = undefined;
  }
  if (unsent) toast(`${unsent === 1 ? "1 waiting message was" : `${unsent} waiting messages were`} not sent because the session stopped. Saved on this browser.`, { failure: true });
  void persistPendingSends();
}

const savingStoppedDrafts = new Set<string>();
async function saveStoppedDraft(machine: StoredMachine, key: string, draft: Draft): Promise<void> {
  if (conversationPersistenceBlocked.has(machine.id) || !draft.id || savingStoppedDrafts.has(draft.id)) return;
  const id = `${machine.id}:stopped-draft:${draft.id}`;
  savingStoppedDrafts.add(draft.id);
  const item = attention.find(item => item.id === id) ?? createAttentionItem({
    id, machineId: machine.id, machineLabel: machine.label, kind: "stopped_message", createdAt: new Date().toISOString(),
  }, {
    headline: "Draft not sent",
    detail: "The session stopped. Your draft is saved in Details; copy it to send to a running supervisor.",
    severity: "critical", action: "none", payload: { session: key.slice(machine.id.length + 1), message: draft.text }, fingerprint: id,
  });
  attention = [item, ...attention.filter(existing => existing.id !== id)];
  try {
    await attentionStore.put(item);
    if (conversationDrafts.get(key)?.id === draft.id) {
      savingStoppedDrafts.delete(draft.id);
      const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
      if (composer?.dataset.threadKey === key && composer.value === draft.text) composer.value = "";
      rememberDraft(key, undefined);
    }
  } catch {
    item.detail = "Browser storage could not save this draft. Keep this page open and copy the words from Details.";
    toast("Could not save the stopped session's draft. Copy it from Saved messages before leaving this page.", { failure: true });
  } finally {
    savingStoppedDrafts.delete(draft.id);
    render();
  }
}

async function restorePaneControlThenFlush(machine: StoredMachine, session: string): Promise<void> {
  const key = sessionKey(machine.id, session);
  if (controlLostToOutage.has(key) && paneControlIsHere(machine.id, session) && !connections.get(machine.id)?.holdsMessages()) {
    controlLostToOutage.delete(key);
    if (leases.get(key)?.held_by_me !== true) {
      await restorePaneControl(machine, session);
      if (selectedMachineId === machine.id && selectedSession === session) render();
    }
  }
  await flushHeldSends(machine, session);
}

async function flushHeldSends(machine: StoredMachine, session: string): Promise<void> {
  const key = sessionKey(machine.id, session);
  await restoredMachines.get(machine.id);
  await persistPendingSends();
  await flushingHeldSends.run(key, async () => {
    if (!heldSends.get(key)?.length) return;
    let catalogRead = false;
    let catalogAttempted = false;
    let waiting = false;
    try {
      const history = conversationHistory(key);
      const queue = heldSends.get(key) ?? [];
      await drainHeld(queue, async (held) => {
        const scope = deliveryScope(machine, session);
        if (!currentScope(machine, scope) || pendingThreadScopes.get(key) !== scopeKey(scope)) return false;
        const approval = liveSendApprovals.get(key);
        const approved = () => !!approval?.has(held.clientRef) && liveSendApprovals.get(key) === approval;
        if (!approved() && !catalogAttempted) {
          catalogAttempted = true;
          try { await connections.get(machine.id)?.refreshSessions(); catalogRead = true; } catch {  }
          await persistPendingSends();
        }
        const attach = attachStates.get(key);
        const validDestination = () => {
          if (!currentScope(machine, scope) || !sessionIsUp(machine.id, session)) return false;
          if (approved()) return true;
          const birth = sessions.get(machine.id)?.find(item => item.name === session)?.started_at;
          const pending = history.pendingSends().find(send => send.id === held.clientRef);
          return catalogRead && attachStates.get(key) === attach && birth !== undefined && pending?.sessionStartedAt === birth;
        };
        if (!validDestination()) { waiting = !catalogRead; return false; }
        const result = await sendJournal.dispatch(scope, held.clientRef, credentialFence(machine),
          () => validDestination() && !conversationPersistenceBlocked.has(machine.id) && !!connections.get(machine.id)?.send(session, supervisorMessage(held.supervisor, held.text, held.clientRef, held.replyTo)));
        if (result === "waiting") { waiting = true; return false; }
        if (result === "not-saved") return false;
        return async () => {
          liveSendApprovals.get(key)?.delete(held.clientRef);
          clearTimeout(held.expiry);
          history.release(held.clientRef);
          if (result === "expired") history.reject(held.clientRef, outageRefusal(machine.label));
          else if (result !== "written") {
            const snapshot = await sendJournal.read(scope);
            history.synchronizePending(snapshot.sends, Date.now(), snapshot.receipts);
          }
        };
      });
      if (queue.length === 0) heldSends.delete(key);
      scheduleReceiptCheck(key);
    } finally {
      settleHeldComposerStatus(machine.id, session);
      updateConversationViews(); renderConversationList();
    }
    return waiting && sessionIsUp(machine.id, session) ? "waiting" : undefined;
  });
}

function supervisorPhrase(machineId: string, session: string): string {
  const project = projectTitle(visibleSessions(machineId).find((item) => item.name === session)?.project_dir);
  return project ? `the ${project} supervisor` : "the supervisor";
}

async function deliverSupervisorMessage(machine: StoredMachine, session: string, supervisor: string, text: string, destination: { birth?: string; databaseId?: string; attach?: AttachSnapshot }, release: () => void, replyTo?: number, retryOf?: string, editOf?: string, reportTextError?: (message: string) => void): Promise<boolean> {
  restoreStoredSends(machine);
  await restoredMachines.get(machine.id);
  if (!sessionIsUp(machine.id, session) && !machineWillReconnect(machine.id)) {
    showComposerStatus(connectionStates.get(machine.id)?.authFailure ? `${pairingRefusal(machine.label)} Your message is kept; re-pair, then send it.` : outageRefusal(machine.label), "error", true);
    return false;
  }
  const key = sessionKey(machine.id, session);
  const history = conversationHistory(key, session);
  const scope = deliveryScope(machine, session);
  if (destination.databaseId !== scope.database_id || (pendingThreadScopes.has(key) && pendingThreadScopes.get(key) !== scopeKey(scope))) {
    showComposerStatus("This conversation's kept messages belong to another pairing. Reopen it before sending from this device.", "error");
    return false;
  }
  pendingThreadScopes.set(key, scopeKey(scope));
  // Dismissed and settled messages must free their places before this one is admitted.
  await persistPendingSends();
  if (!currentScope(machine, scope)) return false;
  if (retryOf) {
    const snapshot = await sendJournal.read(scope);
    history.synchronizePending(snapshot.sends, Date.now(), snapshot.receipts);
    const previous = history.events.find(event => event.kind === "send" && event.value.id === retryOf);
    if (previous?.kind !== "send" || !history.canRetrySend(previous.value)) {
      updateConversationViews(); renderConversationList();
      return false;
    }
  }
  const clientRef = retryOf ?? crypto.randomUUID();
  const at = Date.now();
  const birth = destination.birth;
  const explicitLiveAttach = destination.attach;
  const send: PendingSend = { id: clientRef, target: supervisor, text, state: "held", at, heldAt: at, session, ...(birth === undefined ? {} : { sessionStartedAt: birth }), ...(replyTo === undefined ? {} : { replyTo }) };
  // An edit replaces its refused message in one write, so it needs no free place in a full queue.
  const replaced = editOf ? history.pendingSends().filter(item => item.id === editOf && item.state === "error") : [];
  const result = retryOf
    ? await sendJournal.retry(scope, retryOf, credentialFence(machine), send)
    : await sendJournal.reconcile(scope, replaced, [send], credentialFence(machine));
  if (result === "delivered") {
    const snapshot = await sendJournal.read(scope);
    history.synchronizePending(snapshot.sends, Date.now(), snapshot.receipts);
    updateConversationViews(); renderConversationList();
    return false;
  }
  if (result !== "kept") {
    const message = retryOf ? "This message's delivery state could not be confirmed for a retry. Wait for its receipt before retrying."
      : journalRefusal(result, machine);
    if (result === "too-long" && reportTextError) reportTextError(message);
    else showComposerStatus(message, "error");
    return false;
  }
  if (!currentScope(machine, scope)) { syncJournal(machine); return false; }
  if (explicitLiveAttach?.phase === "live" && attachStates.get(key) === explicitLiveAttach) {
    const approved = liveSendApprovals.get(key) ?? new Set<string>();
    approved.add(clientRef); liveSendApprovals.set(key, approved);
  }
  if (retryOf) {
    const previous = history.events.find(event => event.kind === "send" && event.value.id === retryOf);
    if (previous?.kind !== "send" || !history.canRetrySend(previous.value)) {
      updateConversationViews(); renderConversationList();
      return false;
    }
    history.discardRefused(retryOf);
  }
  if (messageStatus?.session === key && messageStatus.text === QUEUE_FULL) clearComposerStatus();
  if (editOf) { history.retireRefused(editOf); editingRefused = undefined; }
  if ((retryOf || editOf) && messageStatus?.session === key && messageStatus.text === REFUSED_SEE_ABOVE
    && !history.visibleEvents().some((event) => event.kind === "send" && history.isFailedSend(event.value))) clearComposerStatus();
  holdSupervisorMessage(machine, session, clientRef, supervisor, text, replyTo, birth);
  settleSendsForStoppedSessions(machine, sessions.get(machine.id) ?? []);
  updateConversationViews(); renderConversationList();
  if (selectedMachineId === machine.id && selectedSession === session) {
    const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
    if (composer && composer.value.trim() === text) composer.value = "";
    rememberDraft(key, undefined);
    messageDraft = composer?.value ?? "";
    messageDraftSelection = messageDraft.length;
    if (sessionIsUp(machine.id, session)) settleHeldComposerStatus(machine.id, session, true);
    else showHeldSendStatus(machine.id, session);
    composer?.focus();
  }
  release();
  if (sessionIsUp(machine.id, session)) await flushHeldSends(machine, session);
  return true;
}

const acceptingUploads = new Map<string, Promise<void>>();
let composerUploads: typeof import("./composer-uploads") | undefined;
async function loadComposerUploads(): Promise<typeof import("./composer-uploads")> {
  return composerUploads ??= await import("./composer-uploads");
}

async function submitSupervisorMessage(quick?: { text: string; replyTo?: number; retryOf?: string }): Promise<void> {
  const composer = document.querySelector<HTMLTextAreaElement>("#message-text");
  if (!composer) return;
  if (!quick) { bindSlashCommands(composer); if (slashCommands?.palette.submit()) return; }
  const renderedThread = composer.dataset.threadKey;
  const destination = {
    databaseId: selectedMachineId && selectedSession ? sessions.get(selectedMachineId)?.find(item => item.name === selectedSession)?.database_id ?? selectedSession : undefined,
    birth: selectedMachineId && selectedSession ? sessions.get(selectedMachineId)?.find(item => item.name === selectedSession)?.started_at : undefined,
    attach: selectedMachineId && selectedSession && sessionIsUp(selectedMachineId, selectedSession) ? attachStates.get(renderedThread!) : undefined,
  };
  if (renderedThread) await acceptingUploads.get(renderedThread);
  const selectedThread = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
  if (renderedThread !== selectedThread) {
    showComposerStatus("The selected conversation changed. Reopen the conversation before sending.", "error");
    return;
  }
  let text = quick?.text ?? composer.value.trim();
  const originalText = composer.value;
  const reportTextError = quick ? undefined : (message: string) => {
    if (!composer.isConnected || composer.value !== originalText) return;
    clearComposerStatus();
    messageDelivery = undefined;
    document.querySelector<HTMLElement>("#message-delivery")?.setAttribute("hidden", "");
    fieldFeedback(composer).show(message);
  };
  const uploads = !quick && selectedThread ? composerUploads?.draftFor(selectedThread) : undefined;
  const hasAttachments = !!uploads?.hasFiles();
  const replyTo = quick ? quick.replyTo : (selectedThread ? conversationHistory(selectedThread).pinnedAsk()?.notification_id : undefined);
  const editOf = !quick && editingRefused?.threadKey === selectedThread ? editingRefused?.id : undefined;
  if (!text && hasAttachments) text = "Attached files";
  const plan = planSupervisorSend(supervisorSendContext(text));
  if (plan.kind === "blocked") {
    if (plan.block === "empty" && reportTextError) reportTextError(plan.reason);
    else {
      showComposerStatus(plan.reason, sendBlockTone(plan.block));
      composer.focus();
    }
    return;
  }
  fieldFeedback(composer).clear();
  const machine = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  const session = selectedSession;
  const supervisor = machine && session ? supervisorTarget(sessions.get(machine.id)?.find((item) => item.name === session)) : undefined;
  if (!machine || !session || !supervisor) return;
  const submissionKey = sessionKey(machine.id, session);
  const settleDraft = quick ? () => {} : submittingDrafts.begin(submissionKey, originalText, uploads?.fileIds() ?? []);
  if (!settleDraft) return;
  const previousTurn = submissionTurns.get(submissionKey);
  let endTurn!: () => void;
  const turn = new Promise<void>(resolve => { endTurn = resolve; });
  submissionTurns.set(submissionKey, turn);
  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    if (submissionTurns.get(submissionKey) === turn) submissionTurns.delete(submissionKey);
    pendingSubmissions.delete(submissionKey);
    // Attached files stay in the composer until delivery returns, so that draft settles in finally.
    if (!hasAttachments) settleDraft();
    endTurn();
  };
  await previousTurn;
  pendingSubmissions.add(submissionKey);
  try {
  const usageAction: UsageAction | undefined = quick ? (quick.retryOf ? undefined : "ask.answer") : (draftDictated ? "reply.voice" : "reply.typed");
  if (uploads && hasAttachments) {
    clearComposerStatus();
    text = await uploads.prepare(text, async (id, name, data, onProgress) => {
      const connection = connections.get(machine.id);
      if (!connection) throw new Error("The machine is disconnected.");
      try {
        return await connection.uploadFile(session, id, name, data, onProgress);
      } catch (error) {
        const detail = (error as { detail?: string })?.detail;
        if (detail) throw new Error(detail);
        throw error;
      }
    });
  }
  const sent = await deliverSupervisorMessage(machine, session, supervisor, text, destination, release, replyTo, quick?.retryOf, editOf, reportTextError);
  if (sent && uploads && hasAttachments) {
    uploads.clear();
    if (messageStatus?.session === submissionKey && !messageStatus?.held) clearComposerStatus();
    if (composer.isConnected && composer.value === originalText) {
      composer.value = ""; messageDraft = ""; messageDraftSelection = 0;
      rememberDraft(submissionKey, undefined);
    }
  }
  if (sent && usageAction) countUsage(usageAction);
  if (sent && hasAttachments) countUsage("reply.attachment");
  if (sent && !quick) draftDictated = false;
  } catch (error) {
    if (!composerUploads || !(error instanceof composerUploads.UploadPreparationError)) {
      showComposerStatus(error instanceof Error ? error.message : "Files were not sent. Try again.", "error");
    }
  } finally {
    settleDraft();
    release();
  }
}

function capturePairingDraft(): void {
  const technical = document.querySelector<HTMLDetailsElement>("#pair-dialog details.pair-technical");
  if (technical) pairingDraft.technicalOpen = technical.open ? technical.dataset.step as PairingStep : undefined;
  const form = document.querySelector<HTMLFormElement>("#pair-form");
  const addressHelp = form?.querySelector<HTMLDetailsElement>("details.pair-address-help");
  if (addressHelp) pairingDraft.addressHelpOpen = addressHelp.open;
  if (form) pairingDraft = updatePairingDraft(pairingDraft, new FormData(form).entries(), pendingPairing?.kind === "invitation" && !pendingPairing.hubUrl);
}

interface PairDialogPlace { readonly scroll: readonly number[]; readonly focus?: { readonly index: number; readonly tag: string } }
function pairDialogPlace(): PairDialogPlace | undefined {
  const dialog = document.querySelector<HTMLDialogElement>("#pair-dialog");
  const form = dialog?.querySelector<HTMLFormElement>("#pair-form");
  if (!dialog || !form) return undefined;
  const active = document.activeElement;
  const index = active && dialog.contains(active) ? [...dialog.querySelectorAll("*")].indexOf(active) : -1;
  return { scroll: [dialog.scrollTop, form.scrollTop], ...(active && index >= 0 ? { focus: { index, tag: active.tagName } } : {}) };
}
function restorePairDialogPlace(place: PairDialogPlace): void {
  const dialog = document.querySelector<HTMLDialogElement>("#pair-dialog");
  const form = dialog?.querySelector<HTMLFormElement>("#pair-form");
  if (!dialog || !form) return;
  const target = place.focus ? dialog.querySelectorAll("*")[place.focus.index] : undefined;
  if (target instanceof HTMLElement && target.tagName === place.focus?.tag) target.focus({ preventScroll: true });
  [dialog.scrollTop, form.scrollTop] = place.scroll;
}

function render(captureDraft = true, stoppedSelection = false): void {
  if (captureDraft) capturePairingDraft();
  captureMessageDraft();
  const composerWasFocused = document.activeElement?.id === "message-text";
  const threadWasFocused = document.activeElement?.matches(".conversation-reading.thread") === true;
  const focusedControl = document.activeElement instanceof HTMLElement && document.activeElement.id
    && document.activeElement.id !== "message-text" && app.contains(document.activeElement)
    && !document.activeElement.closest("dialog") ? document.activeElement.id : undefined;
  const focusedControlVisible = focusedControl !== undefined && document.activeElement?.matches(":focus-visible") === true;
  const selected = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  const status = selected && selectedSession ? statuses.get(sessionKey(selected.id, selectedSession)) : undefined;
  const compatibility = selected ? compatibilityWarning(selected.id) : undefined;
  const machineConnectionSnapshot = selected ? connectionStates.get(selected.id) : undefined;
  const attachSnapshot = selected && selectedSession ? attachStates.get(sessionKey(selected.id, selectedSession)) : undefined;
  const connectionSnapshot = attachSnapshot ?? machineConnectionSnapshot;
  const headerConnection = selected && selectedSession ? conversationConnection(selected.id, selectedSession) : machineConnectionSnapshot;
  const sessionDown = Boolean(selected && selectedSession) && headerConnection !== undefined && headerConnection.phase !== "live";
  const selectedHubSession = selected && selectedSession
    ? sessions.get(selected.id)?.find((item) => item.name === selectedSession)
    : undefined;
  const supervisor = supervisorTarget(selectedHubSession);
  const sendPlan = planSupervisorSend(supervisorSendContext(messageDraft));
  const sendReason = sendPlan.kind === "blocked" && sendPlan.block !== "empty" ? sendPlan.reason : undefined;
  const composerStatus = messageStatus?.session === (selected && selectedSession ? sessionKey(selected.id, selectedSession) : undefined) ? messageStatus : undefined;
  if (composerStatus?.held && selected && selectedSession) composerStatus.text = heldSendStatus(selected.id, selectedSession);
  const statusIsStale = Boolean(selected) && machineConnectionSnapshot !== undefined
    && ((machineConnectionSnapshot.phase !== "live" && headerConnection?.phase !== "live") || machineConnectionSnapshot.degraded);
  const lastLive = selected ? lastLiveAt.get(selected.id) : undefined;
  const staleStatusAge = lastLive === undefined ? undefined : relativeTimestamp(lastLive);
  const staleStatusTail = staleStatusAge === undefined
    ? ""
    : ` Showing the last state received ${staleStatusAge === "now" ? "just now" : `${staleStatusAge} ago`}.`;
  const pairingLostHere = Boolean(selected) && (machineConnectionSnapshot?.authFailure !== undefined
    || (attachSnapshot?.authFailure !== undefined));
  const unsteadyHere = machineConnectionSnapshot?.phase === "live" && machineConnectionSnapshot.degraded && !sessionDown;
  const staleStatusText = statusIsStale
    ? (pairingLostHere ? `Not live — this browser needs pairing again.${staleStatusTail}`
      : machineConnectionSnapshot?.fatal === true ? `Not live — ${fatalConnectionRecovery(machineConnectionSnapshot.reason)}${staleStatusTail}`
      : unsteadyHere ? `${UNSTEADY_SENTENCE}${staleStatusTail}`
      : `Not live — reconnecting.${staleStatusTail}`)
    : undefined;
  const selectedThreadKey = selected && selectedSession ? sessionKey(selected.id, selectedSession) : undefined;
  const infoItems = dismissableInfoItems(attention);
  const selectedProject = projectTitle(selectedHubSession?.project_dir);
  const sessionTitleText = selectedSession ? [selectedProject ?? selectedSession, selectedProject ? selectedHubSession?.supervisor || selectedSession : undefined].filter(Boolean).join(" ") : "";
  const documentTitle = selectedSession ? `${sessionTitleText} — Cassy Cloud` : "Cassy Cloud";
  if (document.title !== documentTitle) document.title = documentTitle;
  const liveRegions: LiveRegionView = {
    ...(staleStatusText ? { staleNotice: staleStatusText } : {}),
    ...(sendReason ? { sendReason } : {}),
    ...(sendPlan.kind === "blocked" && sendPlan.block === "missing-scope" ? { readOnlyReason: sendPlan.reason } : {}),
    ...(composerStatus ? { messageStatus: { text: composerStatus.text, error: composerStatus.tone === "error" } } : {}),
    pairing: {
      ...(pairingStatus ? { status: pairingStatus } : {}),
      exchangeInFlight: pairingExchangeInFlight,
      createInFlight: pairingCreateInFlight,
      cleanupRetryInFlight: pairingCancellations.retrying,
    },
  };
  const pairingView = [
    pendingPairing?.kind ?? "",
    pendingPairing?.kind === "relay-request" ? pendingPairing.userCode : pendingPairing?.token ?? "",
    pendingPairing?.expiresAt ?? "",
    pairingCleanupFailed ? `cleanup-failed:${pairingCleanupContext.cause}:${pairingCleanupContext.storeOpen ? "store" : ""}:${pairingCleanupContext.rollbackPending ? "rollback" : ""}` : "",
    shownRepairCommand() ?? "",
  ].join("|");
  const signatureParts: ShellSignatureParts = {
    machineId: selectedMachineId,
    session: selectedSession,
    machineIds: [...machines.values()].map((machine) => `${machine.id}:${machine.label}`),
    sessionKeys: [...machines.keys()].flatMap((id) => visibleSessions(id).map((item) => `${id}/${item.name}`)),
    catalogLoaded: machineCatalogLoaded,
    supervisor,
    compatibility,
    pairingView,
  };
  const controls = selected && selectedSession ? supervisorControlState(selected.id, selectedSession, selectedHubSession) : undefined;
  const signatureTail = JSON.stringify([selectedHubSession?.project_dir, selectedHubSession?.harness, selectedHubSession?.model, selectedHubSession?.effort, infoItems.length > 0, launchAvailability()]);
  const signature = shellSignature(signatureParts) + signatureTail;
  const active = document.activeElement;
  const inOpenPalette = active instanceof HTMLElement && active.closest("#command-palette[open]") !== null;
  const composing = (isEditableElement(active) && inAppOrSheet(active)) || inOpenPalette;
  const decision = renderDecision({
    signatureChanged: signature !== lastShellSignature,
    composing: composing && !stoppedSelection,
    pairingStepChanged: pairingView !== lastPairingView,
    focusInPairingDialog: composing && document.querySelector("#pair-dialog")?.contains(active) === true,
  });
  const commandSession = selectedThreadKey ? supervisorCommands.get(selectedThreadKey) : undefined;
  const confirming = commandSession?.intent?.phase === "confirming";
  if (decision !== "shell" || (!stoppedSelection && confirming && deferredRender.deferDuringGesture())) {
    slashCommands?.palette.reconcile();
    syncControls();
    if (decision === "defer") deferredRender.defer();
    renderRegions({ selected, session: selectedSession, status, connectionSnapshot, liveRegions });
    return;
  }
  deferredRender.settled();
  const openSheet = sheetHost(document);
  const openRail = openSheet && seatedRail(openSheet);
  if (openRail) sheetScroll = openRail.scrollTop;
  const attentionPanel = document.querySelector<HTMLElement>("#attention-panel");
  const preservedAttention = attentionPanel?.dataset.viewScope === attentionViewScope() ? attentionPanel : undefined;
  const attentionFocus = preservedAttention?.contains(document.activeElement) ? document.activeElement as HTMLElement : undefined;
  preservedAttention?.remove();
  openRail?.remove();
  const currentGrid = document.querySelector<HTMLElement>("#conversation-stage");
  const priorHeaderMenu = document.querySelector<HTMLElement>("#conversation-more-menu");
  const preservedList = selectedThreadKey && phoneLayout() ? document.getElementById("conversation-list") : null;
  const keepHeaderMenu = Boolean(typeof priorHeaderMenu?.showPopover === "function" && selectedThreadKey
    && currentGrid?.dataset.sessionKey === selectedThreadKey && priorHeaderMenu.matches(":popover-open"));
  const priorPalette = document.querySelector<HTMLDialogElement>("#command-palette");
  const priorPairDialog = document.querySelector<HTMLDialogElement>("#pair-dialog");
  const pairDialogWasOpen = priorPairDialog?.open === true;
  const pairingFeedbackWasFocused = pairDialogWasOpen && document.activeElement?.matches("#pair-dialog .pair-status") === true;
  const pairPlace = pairDialogWasOpen && pairingView === lastPairingView ? pairDialogPlace() : undefined;
  const standingToast = document.querySelector<HTMLElement>("#toast");
  if (standingToast && app.contains(standingToast)) document.body.append(standingToast);
  const preservedGrid = selectedThreadKey && currentGrid?.dataset.sessionKey === selectedThreadKey ? currentGrid : undefined;
  if (!preservedGrid) for (const key of [...mountedThreads]) releaseThread(key);
  const paletteWasOpen = priorPalette?.open === true;
  preservedList?.remove();
  for (const prior of [priorPalette, priorPairDialog]) if (prior?.open) closeModal(prior, { restoreFocus: false });
  const template = document.createElement("template");
  template.innerHTML = `
    ${browserNotice ? `<p class="browser-unsupported" role="alert">${escapeHtml(browserNotice)}</p>` : ""}
    ${commandPaletteOpen ? currentCommandPaletteMarkup() : ""}
    ${pairDialogWasOpen ? pairDialogMarkup() : ""}`;
  const regions = selectedSession ? conversationRegions(selectedThreadKey, supervisor) : {};
  template.content.append(arrangeConversationShell(document, { selected: Boolean(selectedSession), supervisor, projectDir: selectedHubSession?.project_dir, harness: selectedHubSession?.harness, model: selectedHubSession?.model, effort: selectedHubSession?.effort, controls, ended: selectedHubSession?.ended, connectionLabel: selectedMachineId ? conversationHeaderLabel(selectedMachineId, selectedSession) : undefined, host: selected?.label, loaded: machineCatalogLoaded, paired: machines.size > 0, searchQuery: conversationSearchQuery, keyboardHint: keyboardHintOffered(), launch: launchAvailability(), explorerHref: explorerBase ? explorerUrl(explorerBase, selectedHubSession?.cloud_project_id) : null }, regions));
  const composerSlot = document.querySelector("#conversation-composer-slot");
  if (preservedGrid && composerSlot && regions.grid && regions.composer) {
    redrawAround(app, template.content, new Map([[preservedGrid, regions.grid], [composerSlot, regions.composer.parentElement!]]));
    composerSlot.querySelector(":scope > form.message")!.replaceWith(regions.composer);
  } else app.replaceChildren(template.content);
  if (preservedList && selectedThreadKey) {
    const current = preservedList.querySelector('.conversation-row[aria-current="true"]');
    const next = preservedList.querySelector(`.conversation-row[data-thread-key="${CSS.escape(selectedThreadKey)}"]`);
    if (current !== next) {
      current?.setAttribute("aria-current", "false");
      next?.setAttribute("aria-current", "true");
    }
    document.getElementById("conversation-list")?.replaceWith(preservedList);
  }
  if (preservedAttention) document.querySelector<HTMLElement>("#attention-panel")?.replaceWith(preservedAttention);
  const visibleToast = document.querySelector<HTMLElement>("#toast.visible");
  if (visibleToast) placeToast(visibleToast);
  restoreMessageDraft();
  if (composerWasFocused) queueMicrotask(() => document.querySelector<HTMLTextAreaElement>("#message-text")?.focus());
  if (threadWasFocused && !composerWasFocused) landFocus([focusTargets.thread], { keep: true, waitMs: 500 });
  lastShellSignature = signature;
  lastPairingView = pairingView;
  if (slashCommands && !slashCommands.input.isConnected) {
    slashCommands.palette.dispose();
    slashCommands = undefined;
  }
  bindEvents();
  if (commandPaletteOpen) {
    const palette = document.querySelector<HTMLDialogElement>("#command-palette");
    if (palette) {
      openModal(palette, { replaces: paletteWasOpen ? priorPalette : undefined, opener: paletteWasOpen ? undefined : commandPaletteOpener ?? null, fallbackOpener: "#command-palette-toggle", focus: "#command-palette-query" });
      bindCommandPalette(palette);
    }
  }
  if (pairDialogAutoOpen) {
    pairDialogAutoOpen = false;
    openPairDialog();
  }
  if (pairDialogWasOpen) {
    const dialog = document.querySelector<HTMLDialogElement>("#pair-dialog")!;
    bindPairDialog();
    openModal(dialog, { replaces: priorPairDialog, fallbackOpener: "#pair-toggle" });
    if (pairPlace) restorePairDialogPlace(pairPlace);
    if (pairingFeedbackWasFocused) focusPairingFeedback(dialog);
  }
  const raisedToast = document.querySelector<HTMLElement>("#toast.visible");
  if (raisedToast && openModalDialog()) placeToast(raisedToast);
  renderRegions({ selected, session: selectedSession, status, connectionSnapshot, liveRegions });
  if (keepHeaderMenu && phoneLayout() && !contextSheetOpen()) {
    document.getElementById("conversation-more")?.click();
    const restored = focusedControl ? document.getElementById(focusedControl) : null;
    if (restored?.closest("#conversation-more, #conversation-more-menu")) restored.focus({ preventScroll: true });
  }
  slashCommands?.palette.reconcile();
  syncControls();
  if (attentionFocus?.isConnected && document.activeElement === document.body) attentionFocus.focus({ preventScroll: true });
  if (!composerWasFocused && focusedControl && (document.activeElement === document.body || document.activeElement === null)) {
    document.getElementById(focusedControl)?.focus({ preventScroll: true, focusVisible: focusedControlVisible } as FocusOptions);
  }
}

function conversationRegions(threadKey: string | undefined, supervisor: string | undefined): ConversationRegions {
  const build = (markup: string): HTMLElement => {
    const template = document.createElement("template");
    template.innerHTML = markup;
    return template.content.firstElementChild as HTMLElement;
  };
  const grid = build(`<section id="conversation-stage" class="conversation-stage" data-testid="conversation-stage"${threadKey ? ` data-session-key="${escapeHtml(threadKey)}"` : ""}><div class="empty"></div></section>`);
  return {
    grid,
    composer: build(composerMarkup(supervisor)),
    status: build('<div id="status-view" data-testid="status-view"></div>'),
    attention: build('<section id="attention-panel" class="attention-panel" data-testid="attention-panel"></section>'),
  };
}

interface RegionContext {
  readonly selected: StoredMachine | undefined;
  readonly session: string | undefined;
  readonly status: Record<string, unknown> | undefined;
  readonly connectionSnapshot: ConnectionState | undefined;
  readonly liveRegions: LiveRegionView;
}

function renderRegions(context: RegionContext): void {
  const networkHelp = document.querySelector<HTMLElement>("#network-access-help");
  const machineState = context.selected ? connectionStates.get(context.selected.id) : undefined;
  const help = machineState?.authFailure ? undefined
    : context.connectionSnapshot?.networkAccessHelp ?? machineState?.networkAccessHelp;
  if (networkHelp) {
    networkHelp.hidden = !help;
    if (networkHelp.textContent !== (help ?? "")) networkHelp.textContent = help ?? "";
  }
  renderConversationList();
  renderAttention();
  renderStatus(context.status);
  syncConversationContext();
  restoreSheetScroll();
  restoreSheetFocus();
  applyLiveRegions(document, context.liveRegions);
  syncTeamView(context.status, context.liveRegions.staleNotice);
  if (context.selected && context.session && context.connectionSnapshot) {
    renderConnectionSurface(context.selected.id, context.session, context.connectionSnapshot);
  }
  syncConnectionViewTicker();
  syncEarlyThread();
  syncConversationActions();
  if (context.selected && context.session) {
    const machineId = context.selected.id;
    const session = context.session;
    const state = sessionStates.get(sessionKey(machineId, session));
    if (state) queueMicrotask(() => void renderSessionState(machineId, session, state));
  }
  syncEndedComposer(app, context.selected && context.session ? sessions.get(context.selected.id)?.find((item) => item.name === context.session)?.ended : undefined);
  syncPairingCountdown();
}

const listedActivitySeen = new Map<string, { stamp: number; seen: number }>();

function listedActivityAt(machineId: string, session: string, stamp: number, now: number = Date.now()): number {
  const key = sessionKey(machineId, session);
  const { at, seen } = machineActivityAt(stamp, conversationHistories.get(key)?.machineLead(), listedActivitySeen.get(key), now);
  if (seen) listedActivitySeen.set(key, seen);
  return at;
}

function sessionActivity(machineId: string, session: string): { at?: number; label?: string; terminal?: boolean } | undefined {
  const hubSession = sessions.get(machineId)?.find((item) => item.name === session);
  const stamp = hubSession?.last_activity_at ? Date.parse(hubSession.last_activity_at) : NaN;
  const listed = Number.isFinite(stamp) ? listedActivityAt(machineId, session, stamp) : NaN;
  const prefix = `${sessionKey(machineId, session)}:`;
  const pane = Math.max(-Infinity, ...[...paneLastActivity].flatMap(([key, at]) => key.startsWith(prefix) ? [at] : []));
  if (Number.isFinite(pane) && (!Number.isFinite(listed) || pane > listed)) return { at: pane, label: "terminal output", terminal: true };
  if (Number.isFinite(listed)) return { at: listed, ...(hubSession?.last_activity ? { label: hubSession.last_activity } : {}) };
  return undefined;
}

async function endConversationSession(row: ConversationRow): Promise<void> {
  const connection = connections.get(row.machineId);
  if (!connection) throw new Error("this machine is not connected");
  const destination = sessions.get(row.machineId)?.find(item => item.name === row.session);
  if (!destination || !sessionRunning(destination) || destination.started_at !== row.birth) throw new Error("Session unavailable.");
  await connection.endSession(row.session, destination.started_at);
  countUsage("session.end");
  const current = sessions.get(row.machineId)?.find(item => item.name === row.session);
  const machine = machines.get(row.machineId);
  if (current?.started_at === destination.started_at && machine) {
    const stopped: HubSession = { ...destination, liveness: "stale_metadata" };
    connection.setSessionEnded(row.session, true);
    settleSendsForStoppedSessions(machine, [stopped]);
    sessions.set(row.machineId, reconcileCatalog(sessions.get(row.machineId) ?? [], [], [stopped]));
    if (!conversationPersistenceBlocked.has(row.machineId)) catalogCache.save(row.machineId, sessions.get(row.machineId)!);
  }
  if (selectedMachineId === row.machineId && selectedSession === row.session) commitSelection({ machineId: row.machineId });
  render();
  if (!conversationRows.some(other => sessionProjectKey(other) === sessionProjectKey(row) && other.key !== row.key)) {
    toast(`${row.supervisor} on ${machineName(row.host)} ended.`);
  }
}

const bestowedCrowns = new Map<string, ProjectCrown>();

async function bestowProjectCrown(row: ConversationRow): Promise<void> {
  const connection = connections.get(row.machineId);
  if (!connection) throw new Error("this machine is not connected");
  const { outcome } = await connection.operation(row.session, { op_id: newOperationId(), op: { kind: "bestow_crown" }, expected: {} });
  countUsage("crown.bestow");
  const prior = row.canBestow;
  if (prior) {
    const at = Math.max(Date.now(), Date.parse(prior.renewed_at) + 1);
    bestowedCrowns.set(row.key, {
      holder: typeof outcome?.holder === "string" ? outcome.holder : row.supervisor,
      machine: typeof outcome?.machine === "string" ? outcome.machine : machineName(row.host),
      renewed_at: new Date(at).toISOString(),
      passes_at: new Date(at + Date.parse(prior.passes_at) - Date.parse(prior.renewed_at)).toISOString(),
      held_by_session: true,
    });
  }
  await Promise.all([...connections.values()].map(each => each.refreshSessions().catch(() => undefined)));
  render();
}

const rowActivityHighWater = new Map<string, number>();
function clearConversationSearch(): void {
  conversationSearchQuery = "";
  const search = document.querySelector<HTMLInputElement>("#conversation-search");
  if (search) search.value = "";
  renderConversationList();
}

let refreshPaletteEnterTarget: (() => void) | undefined;

function conversationNeedsYou(machineId: string, session: string): boolean {
  const key = sessionKey(machineId, session);
  const model = conversationRows.find((candidate) => candidate.key === key);
  return Boolean(model && (model.attention > 0 || (model.unread ?? 0) > 0));
}

function markConversationEnterTarget(container: HTMLElement): HTMLButtonElement | undefined {
  const search = document.querySelector<HTMLInputElement>("#conversation-search");
  const target = conversationSearchQuery.trim() ? [...container.querySelectorAll<HTMLButtonElement>(".conversation-row")].find((node) => !node.closest("[hidden]")) : undefined;
  for (const row of container.querySelectorAll<HTMLElement>(".conversation-row[data-enter-target]")) if (row !== target) delete row.dataset.enterTarget;
  if (target) {
    target.dataset.enterTarget = "true";
    if (!target.id) target.id = `conversation-row-${(target.dataset.threadKey ?? "").replace(/[^A-Za-z0-9_-]/g, "-")}`;
    search?.setAttribute("aria-activedescendant", target.id);
  } else search?.removeAttribute("aria-activedescendant");
  return target;
}

let conversationListScroll = 0;
let revealedConversation: string | undefined;

function keepConversationListPlace(container: HTMLElement, selectedKey: string | undefined): void {
  if (container.dataset.placeKept !== "true") {
    container.dataset.placeKept = "true";
    if (container.scrollTop === 0) container.scrollTop = conversationListScroll;
    else conversationListScroll = container.scrollTop;
    container.addEventListener("scroll", () => { conversationListScroll = container.scrollTop; }, { passive: true });
  }
  if (selectedKey === revealedConversation) return;
  if (!selectedKey) { revealedConversation = undefined; return; }
  const row = [...container.querySelectorAll<HTMLElement>(".conversation-row")].find((node) => node.dataset.threadKey === selectedKey);
  if (!row || container.clientHeight === 0) return;
  revealedConversation = selectedKey;
  const end = row.nextElementSibling instanceof HTMLElement && row.nextElementSibling.classList.contains("conversation-end") ? row.nextElementSibling : row;
  const box = container.getBoundingClientRect();
  const top = row.getBoundingClientRect().top - box.top;
  const bottom = end.getBoundingClientRect().bottom - box.top;
  if (top < 0) container.scrollTop += top;
  else if (bottom > container.clientHeight) container.scrollTop += Math.min(top, bottom - container.clientHeight);
  conversationListScroll = container.scrollTop;
}

function returnToConversationRow(openedKey: string | undefined): void {
  const container = document.querySelector<HTMLElement>("#conversation-list");
  const rows = [...document.querySelectorAll<HTMLButtonElement>("#conversation-list .conversation-row")];
  const row = rows.find((node) => node.dataset.threadKey === openedKey) ?? rows[0];
  if (!row) return;
  if (container && container.scrollTop !== conversationListScroll) container.scrollTop = conversationListScroll;
  row.focus({ preventScroll: true });
  if (!container) return;
  const box = container.getBoundingClientRect();
  const rect = row.getBoundingClientRect();
  if (rect.top < box.top) container.scrollTop += rect.top - box.top;
  else if (rect.bottom > box.bottom) container.scrollTop += rect.bottom - box.bottom;
  conversationListScroll = container.scrollTop;
}

let hiddenConversationListTimer: number | undefined;

function renderConversationList(): void {
  renderMachineRegister();
  syncCassyBadge();
  const container = document.querySelector<HTMLElement>("#conversation-list");
  if (!container) return;
  const waitingAsks = new Map<string, string>();
  const rows: ConversationRow[] = [...machines.values()].flatMap((machine) => visibleSessions(machine.id).filter((session) => supervisorTarget(session)).map((session) => {
    const key = sessionKey(machine.id, session.name);
    const selected = machine.id === selectedMachineId && session.name === selectedSession;
    const events = conversationHistories.get(key)?.events ?? [];
    const replyIds = events.flatMap((event) => event.kind === "reply" && event.value.kind !== "progress" ? [event.value.notification_id] : []);
    const replies = replyIds.length;
    if (selected && teamOpenKey !== key && !document.hidden && !document.documentElement.hasAttribute("data-ambient")) {
      readReplies.set(key, replies);
      const newest = replyIds.reduce((max, id) => Number.isSafeInteger(id) && id > max ? id : max, readMarks.get(key) ?? -1);
      if (newest >= 0 && newest !== readMarks.get(key)) { readMarks.set(key, newest); readMarkStorage.save(key, newest); }
    }
    const mark = readMarks.get(key);
    const unreadCount = mark === undefined ? Math.max(0, replies - (readReplies.get(key) ?? 0)) : replyIds.filter((id) => id > mark).length;
    const asks = conversationHistories.get(key)?.waiting() ?? [];
    const waiting = asks.length;
    if (!session.ended) for (const ask of asks) waitingAsks.set(`${key}\u0000${ask.notification_id}`, key);
    const activity = sessionActivity(machine.id, session.name);
    const lastTurn = conversationHistories.get(key)?.lastActivityAt() ?? -Infinity;
    const activityAt = Math.max(activity?.at ?? -Infinity, lastTurn, rowActivityHighWater.get(key) ?? -Infinity);
    const active = Number.isFinite(activityAt) ? activityAt : undefined;
    if (active !== undefined) rowActivityHighWater.set(key, active);
    const time = active === undefined ? undefined : activityTime(active);
    const started = session.started_at === undefined ? NaN : Date.parse(session.started_at);
    const plainLabel = activity?.terminal ? activity.label : plainActivity(activity?.label);
    const activityLabel = active === undefined ? undefined : emptyActivityText({ at: active, ...(active === activity?.at && plainLabel ? { label: plainLabel } : {}) }, Date.now());
    const summary = sessionSummaries.get(key);
    const needsYou = waiting > 0;
    const machineState = reachableMachineState(machine.id);
    const machineOnline = machineState?.phase === "live" && session.machine_online !== false;
    const machineOutage = !machineOnline && !machineState?.authFailure && machineState?.fatal !== true && !machineState?.networkAccessHelp;
    const history = conversationHistories.get(key);
    const working = history && supervisorWorking(history, connectionStates.get(machine.id), [...paneLastActivity].some(([paneId, at]) => paneId.startsWith(`${key}:`) && Date.now() - at < WORKING_WINDOW_MS));
    return {
      birth: session.started_at,
      finish: machine.scopes.includes("pane-input") && !session.dormant && hubSupports(machine.id, "supervisor_commands")
        ? (row: ConversationRow) => void requestCardCommand(row, "finish") : undefined,
      finishReceipt: selected ? undefined : supervisorCommands.get(key)?.finishReceipt,
      mcp_reload_needed: session.mcp_reload_needed,
      supervisor_build: session.supervisor_build,
      crown: projectCrown([session, { crown: bestowedCrowns.get(key) }]),
      key, queuedReloadRequiresRestart: sessionStates.get(key)?.queued_reload_requires_restart, queuedReloadReason: sessionStates.get(key)?.queued_reload_reason, reloadCommand: supervisorCommands.get(key)?.entries.find(entry => entry.id === "mcp"), reloadReceipt: (supervisorCommands.get(key)?.visibleReceipts ?? []).filter(receipt => receipt.command === "mcp").at(-1), reloadPending: pendingCardCommand?.command === "mcp" && pendingCardCommand.machineId === machine.id && pendingCardCommand.session === session.name, reloadUnavailable: !machine.scopes.includes("pane-input") ? "This browser was paired without command control. Pair again with pane:input." : undefined, mcp_version: !session.dormant && session.liveness === "live" ? session.mcp_version : undefined, mcp_loaded_at: !session.dormant && session.liveness === "live" ? session.mcp_loaded_at : undefined, installed_version: session.installed_version, installed_at: session.installed_at, ended: session.ended, dismissed: session.dismissed, harness: session.harness, account_email: session.account_email, supervisor_route: session.supervisor_route, project: session.project, projectName: session.project_name, machine_online: machineOnline, workerCount: session.workers.length + remoteWorkers(machine.id, session).length, needsYou, operatorReason: waiting > 0 ? "Waiting for your answer" : undefined, operatorQuestion: waiting > 0 ? waitingQuestion(history) : undefined, statusLine: projectStatusLine(statuses.get(key), [session.supervisor, ...((statuses.get(key)?.agents as FleetAgent[] | undefined) ?? []).filter(agent => agent.name === session.supervisor).map(agent => agent.id)].filter((name): name is string => Boolean(name))),  supervisorState: needsYou ? "needs-you" : !machineOnline ? "offline" : working || (summary && !["idle", "blocked"].includes(summary.phase)) ? "working" : "idle", machineId: machine.id, session: session.name, supervisor: session.supervisor, projectDir: session.project_dir, host: machine.label, activityAt: active, ...(Number.isFinite(started) ? { startedAt: started } : {}), canEnd: !session.ended && fleetControlGate(machine.scopes, "end-session", location.origin).allowed, freshness: activityLabel ?? "No activity seen yet", when: time?.short, whenSpoken: time?.spoken, preview: conversationHistories.get(key)?.preview(), draft: conversationDrafts.get(key)?.text, activityLine: plainActivity(session.last_activity), unreachable: Boolean(session.unreachable), standby: session.standby === true, connection: machineOutage ? "Last known" : pendingSessionLabel(session, machineState?.phase === "live") ?? (session.dormant ? "Dormant" : session.liveness === "live" ? `${conversationStatusLabel(machine.id, session.name)}${session.stale ? " · last known" : ""}` : "Session unavailable"), interrupted: !machineOutage && session.liveness === "live" && (session.stale === true || INTERRUPTED_LABELS.has(conversationStatusLabel(machine.id, session.name))), attention: waiting, unread: unreadCount, selected };
  }));
  conversationRows = rows;
  if (selectedSession && phoneLayout()) {
    hiddenConversationListTimer ??= window.setTimeout(() => {
      hiddenConversationListTimer = undefined;
      const list = document.querySelector<HTMLElement>("#conversation-list");
      if (list) renderConversationRows(list, conversationRows);
    }, 0);
  } else {
    window.clearTimeout(hiddenConversationListTimer);
    hiddenConversationListTimer = undefined;
    renderConversationRows(container, rows);
  }
  themes.setSceneNeedsYou(rows.filter(row => row.needsYou).length);
  setTankWaiting(waitingAsks);
  refreshPaletteEnterTarget?.();
  const state = document.querySelector<HTMLElement>("#conversation-connection");
  if (state && selectedMachineId) {
    const observedConnection = conversationConnection(selectedMachineId, selectedSession);
    state.dataset.phase = observedConnection?.phase ?? "unknown";
    state.dataset.degraded = String(observedConnection?.phase === "live" && observedConnection.degraded === true);
    const label = conversationHeaderLabel(selectedMachineId, selectedSession);
    state.setAttribute("aria-live", bannerStatesConnection(selectedMachineId, selectedSession) ? "off" : "polite");
    if (state.dataset.label !== label) {
      state.dataset.label = label;
      state.textContent = label;
      state.hidden = !label;
    }
  }
  scheduleConversationLayout();
  refreshConnectionLog?.();
}

function renderConversationRows(container: HTMLElement, rows: ConversationRow[]): void {
  const shown = groupConversationRows(filterConversationRows(rows, conversationSearchQuery));
  conversationList.render(container, shown, (row, event) => {
    if (conversationSearchQuery) clearConversationSearch();
    countUsage(phoneLayout() ? "phone.conversation.open" : "conversation.open");
    if (row.group && row.group.size > 1) countUsage("session.compare");
    const deferAttach = Boolean(event?.detail && phoneLayout() && finePointerClick(event));
    landAfterOpen(openSession(row.machineId, row.session, deferAttach), event);
  }, endConversationSession, { bestow: bestowProjectCrown, canBestow: row => {
    const session = sessions.get(row.machineId)?.find(item => item.name === row.session);
    return session?.liveness === "live" && !session.dormant && fleetControlGate(machines.get(row.machineId)?.scopes ?? [], "bestow-crown", location.origin).allowed;
  }, reload: row => { void requestCardCommand(row, "mcp"); }, resume: row => { void resumeStandby(row); }, machines: [...machines.values()].map((machine) => {
    const state = reachableMachineState(machine.id);
    return { id: machine.id, label: machine.label, online: state?.phase === "live", offlineSince: state && state.phase !== "live" ? state.connectingSince ?? state.since : undefined, runtime: machineInfo.get(machine.id)?.version, installed: machineInstalledVersion(machine.id), latestRelease: latestRelease.version };
  }), restartHub, hubRestartDenied: id => {
    const gate = fleetControlGate(machines.get(id)?.scopes ?? [], "restart-hub", location.origin);
    return gate.allowed ? undefined : gate.reason;
  }, searchActive: Boolean(conversationSearchQuery.trim()) });
  renderStoppedMessageNotices(container);
  markConversationEnterTarget(container);
  const empty = document.querySelector<HTMLElement>("#conversation-empty");
  if (empty) {
    empty.hidden = shown.length > 0;
    const listState = rows.length > 0 ? { kind: "text" as const, text: conversationNoMatchText(conversationSearchQuery) } : conversationListState(machineCatalogLoaded, [...machines.keys()].map((id) => ({ catalogReceived: fleetCatalogUpdatedAt.has(id), phase: connectionStates.get(id)?.phase, browserBlocked: Boolean(connectionStates.get(id)?.networkAccessHelp) })));
    const markup = listState.kind === "loading" ? conversationSkeletonMarkup() : "";
    if (listState.kind === "loading") { if (empty.dataset.state !== "loading") empty.innerHTML = markup; }
    else empty.textContent = rows.length > 0 ? listState.text : [listState.text, keptMessagesLine()].filter(Boolean).join(" ");
    empty.dataset.state = listState.kind;
  }
}

function renderStoppedMessageNotices(container: HTMLElement): void {
  const notices = attention.filter(item => item.kind === "stopped_message" && !item.acknowledgedAt);
  let panel = document.querySelector<HTMLElement>("#stopped-message-notices");
  if (!notices.length) { panel?.remove(); return; }
  if (!panel) {
    panel = document.createElement("section"); panel.id = "stopped-message-notices";
    panel.setAttribute("aria-label", "Saved messages");
  }
  container.append(panel);
  renderAttentionPanel(panel, notices, {
    dismiss: acknowledgeAttentionGroup, act: performAttentionAction,
    copy: async payload => { await navigator.clipboard.writeText(payload); toast("Details copied"); },
  });
  const heading = panel.querySelector("h2"); if (heading) heading.textContent = "Saved messages";
}

function keptMessagesLine(): string {
  const kept = new Map<string, number>();
  for (const [key, queue] of heldSends) {
    const machine = [...machines.values()].find((item) => key.startsWith(`${item.id}:`));
    if (machine && queue.length && !fleetCatalogUpdatedAt.has(machine.id)) kept.set(machine.label, (kept.get(machine.label) ?? 0) + queue.length);
  }
  return [...kept].map(([label, count]) => `${count === 1 ? "1 message" : `${count} messages`} kept for ${label} will go out once it answers.`).join(" ");
}

function conversationHeaderLabel(machineId: string, session: string | undefined): string {
  if (sessions.get(machineId)?.find((item) => item.name === session)?.ended) return "Ended";
  return pendingSessionLabel(visibleSessions(machineId).find((item) => item.name === session), connectionStates.get(machineId)?.phase === "live") ?? conversationStatusLabel(machineId, session);
}

function conversationStatusLabel(machineId: string, session: string | undefined): string {
  return fleetConnectionLabel(conversationStatusState(machineId, session), machineId);
}

function conversationStatusState(machineId: string, session: string | undefined): ConnectionState | undefined {
  const machine = connectionStates.get(machineId);
  if (session && machine?.phase === "live") {
    const key = sessionKey(machineId, session);
    const attach = attachStates.get(key);
    if (attach && !sessionsEverLive.has(key) && (attachInProgress(attach) || firstAttachRetry(attach, false))) return machine;
  }
  return conversationConnection(machineId, session);
}

function fleetConnectionLabel(state: ConnectionState | undefined, machineId?: string): string {
  return machineConnectionLabel(state, machineId ? lastLiveAt.has(machineId) : true);
}

function compatibilityWarning(machineId: string): string | undefined {
  const info = machineInfo.get(machineId);
  if (!info) return "Compatibility check unavailable: this hub may be older or newer. Read-only discovery may work, but controls stay disabled until it reports capabilities.";
  const missing = ["session_index", "daemon_attach", "machine_events"].filter((capability) => !info.capabilities.includes(capability));
  if (info.schema_version !== 1 || missing.length > 0) {
    return `Hub ${info.version} is version-skewed (schema ${info.schema_version}; missing ${missing.join(", ") || "no required capabilities"}). Upgrade or use a compatible Cassy Cloud build; unsupported controls are disabled.`;
  }
  return undefined;
}

function attentionViewScope(): string {
  const view = [selectedMachineId, selectedSession];
  const roster = [...sessions].flatMap(([id, entries]) => entries.map(entry => [id, entry.name]));
  return JSON.stringify([view, roster]);
}

function renderAttention(): void {
  const container = document.querySelector<HTMLElement>("#attention-panel");
  if (!container) { syncConversationAttention(0); return; }
  container.dataset.viewScope = attentionViewScope();
  const visibleAttention = attention.filter((item) => item.machineId === selectedMachineId && (!item.session || item.session === selectedSession));
  contextAttention = groupAttention(visibleAttention).length;
  if (!phoneLayout() || attentionSheetOpen) renderAttentionPanel(container, visibleAttention, {
    dismiss: acknowledgeAttentionGroup,
    act: performAttentionAction,
    copy: async (payload) => {
      await navigator.clipboard.writeText(payload);
      toast("Details copied");
    },
  }, {
    animateIds: newCriticalAttentionIds, reclassifyIds: reclassifiedAttentionIds, outage: attentionOutage()?.text,
    ...(selectedMachineId ? { openConversation: { machineId: selectedMachineId, ...(selectedSession ? { session: selectedSession } : {}) } } : {}),
    sessionLabel: (item) => {
      const session = sessions.get(item.machineId)?.find((session) => session.name === item.session);
      return session ? [projectTitle(session.project_dir), session.supervisor].filter(Boolean).join(" · ") || undefined : undefined;
    },
  });
  scheduleConversationLayout();
  syncConversationAttention(selectedSession ? coalesceAttention(visibleAttention).length : 0);
}

let attentionSheetOpen = false;
let progressSheetSession: string | undefined;
const progressSheetOpen = () => progressSheetSession !== undefined;
const contextSheetOpen = () => attentionSheetOpen || progressSheetOpen();
function syncConversationAttention(count: number): void {
  const badge = document.querySelector<HTMLButtonElement>("#conversation-attention");
  if (badge) {
    const view = conversationAttentionBadge(count);
    badge.hidden = view.hidden;
    badge.setAttribute("aria-label", view.label);
    badge.setAttribute("aria-expanded", String(attentionSheetOpen && count > 0));
    const text = badge.querySelector(".conversation-attention-count");
    if (text && text.textContent !== view.text) text.textContent = view.text;
    const more = document.querySelector<HTMLButtonElement>("#conversation-more");
    const moreCount = more?.querySelector<HTMLElement>(".conversation-more-count");
    if (moreCount) { moreCount.hidden = view.hidden; moreCount.textContent = view.text; }
    more?.setAttribute("aria-label", view.hidden ? "More conversation actions" : `More conversation actions; ${view.label}`);
  }
  if (attentionSheetOpen && (count < 1 || !phoneLayout())) {
    if (count < 1 && selectedSession) closeAttentionSheet();
    else { attentionSheetOpen = false; badge?.setAttribute("aria-expanded", "false"); }
  }
  if (progressSheetOpen() && (!phoneLayout() || !selectedSession || progressSheetSession !== sessionKey(selectedMachineId ?? "", selectedSession))) progressSheetSession = undefined;
  applyAttentionSheet();
}
function conversationWhere(): string {
  const machine = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  const session = selectedMachineId && selectedSession ? sessions.get(selectedMachineId)?.find((item) => item.name === selectedSession) : undefined;
  return contextSheetWhere({ projectDir: session?.project_dir, supervisor: session?.supervisor, host: machine?.label });
}
function syncProgressSheetWhere(): void {
  const heading = document.querySelector<HTMLElement>("#context-progress-heading");
  let line = document.querySelector<HTMLElement>(".conversation-context .context-sheet-where");
  const where = progressSheetOpen() ? conversationWhere() : "";
  if (!where || !heading) { line?.remove(); return; }
  if (!line) { line = document.createElement("p"); line.className = "context-sheet-where"; line.id = "context-sheet-where"; line.dataset.testid = "context-sheet-where"; heading.after(line); }
  if (line.textContent !== where) line.textContent = where;
}
let sheetFocus: HTMLElement | undefined;
let sheetFocusKey: string | undefined;
let sheetScroll: number | undefined;
function contextSheetHost(): HTMLDialogElement {
  let host = sheetHost(document);
  if (!host) {
    host = createSheetHost(app);
    bindModal(host, { afterDismiss: closeContextSheet });
    host.addEventListener("focusout", releaseDeferredRender);
  }
  return host;
}
function applyAttentionSheet(): void {
  syncProgressSheetWhere();
  const fleetEntry = document.querySelector<HTMLButtonElement>("#conversation-fleet");
  fleetEntry?.setAttribute("aria-expanded", String(progressSheetOpen()));
  const close = document.querySelector<HTMLButtonElement>(".conversation-context .context-sheet-close");
  close?.setAttribute("aria-label", progressSheetOpen() ? "Close tasks & progress" : "Close attention");
  const rail = document.querySelector<HTMLElement>(".conversation-context");
  if (progressSheetOpen() && rail) {
    rail.dataset.open = "true"; rail.removeAttribute("aria-hidden");
    const progress = rail.querySelector<HTMLElement>('[data-section="progress"]');
    if (progress) progress.hidden = false;
  }
  let host = sheetHost(document);
  if (contextSheetOpen() && rail) {
    host = contextSheetHost();
    seatRail(host, rail, progressSheetOpen() ? "progress" : "attention");
    openModal(host, { focus: ".context-sheet-close" });
  } else if (host) {
    closeModal(host, { restoreFocus: false });
    if (seatedRail(host)) { returnRail(host, document.querySelector(".conversation-shell")); syncConversationContext(); }
  }
  placeFleetUndo();
  if (!contextSheetOpen()) { sheetFocus = undefined; sheetFocusKey = undefined; }
}
function restoreSheetScroll(): void {
  const top = sheetScroll;
  sheetScroll = undefined;
  const host = sheetHost(document);
  const rail = host && seatedRail(host);
  if (rail && top !== undefined) rail.scrollTop = top;
}
function restoreSheetFocus(): void {
  const host = sheetHost(document);
  if (!host?.open || !contextSheetOpen() || host.contains(document.activeElement) || modalAbove(host)) return;
  const back = (sheetFocus?.isConnected && host.contains(sheetFocus) ? sheetFocus : undefined)
    ?? (sheetFocusKey === undefined ? undefined : findByFocusKey(host, sheetFocusKey))
    ?? host.querySelector<HTMLElement>(".context-sheet-close");
  back?.focus({ preventScroll: true });
}
document.addEventListener("focusin", (event) => {
  if (!contextSheetOpen() || !(event.target instanceof HTMLElement)) return;
  const host = sheetHost(document);
  if (host && seatedRail(host)?.contains(event.target)) { sheetFocus = event.target; sheetFocusKey = focusKey(event.target); }
});
function openAttentionSheet(): void {
  progressSheetSession = undefined;
  attentionSheetOpen = true;
  syncConversationContext();
  renderAttention();
  document.querySelector<HTMLButtonElement>("#conversation-attention")?.setAttribute("aria-expanded", "true");
}
function openProgressSheet(): void {
  if (!selectedMachineId || !selectedSession) return;
  attentionSheetOpen = false;
  progressSheetSession = sessionKey(selectedMachineId, selectedSession);
  renderStatus(statuses.get(progressSheetSession));
  syncConversationContext();
  applyAttentionSheet();
}
function closeContextSheet(): void {
  if (!progressSheetOpen()) { closeAttentionSheet(); return; }
  dismissFleetPanel(false);
  progressSheetSession = undefined;
  syncConversationContext();
  applyAttentionSheet();
  focusConversationAction(document, "conversation-fleet");
}

function closeAttentionSheet(): void {
  if (!attentionSheetOpen) return;
  attentionSheetOpen = false;
  applyAttentionSheet();
  const badge = document.querySelector<HTMLButtonElement>("#conversation-attention");
  badge?.setAttribute("aria-expanded", "false");
  if (badge && !badge.hidden) focusConversationAction(document, "conversation-attention"); else landFocus([focusTargets.thread]);
}

function attentionOutage(): { readonly text: string; readonly word: string } | undefined {
  const covered: (readonly [string, ConnectionState | undefined])[] = selectedMachineId ? [[selectedMachineId, conversationConnection(selectedMachineId, selectedSession)]] : [];
  const down = covered
    .filter(([id, state]) => lastLiveAt.has(id) && state !== undefined && (state.phase === "live" ? state.degraded : state.phase !== "idle"))
    .map(([id, state]) => {
      const label = machines.get(id)?.label ?? "A machine";
      const phase = fleetConnectionLabel(state, id);
      return {
        phase,
        fatal: connectionStates.get(id)?.fatal === true,
        text: phase === "Reconnecting" ? `${label} is reconnecting` : phase === UNSTEADY ? `${label}: ${UNSTEADY_SENTENCE.toLowerCase().replace(/…$/, "")}` : `${label}: ${phase}`,
      };
    });
  if (!down.length) return undefined;
  return { text: `Not all clear. ${down.map((item) => item.text).join("; ")}.`, word: down.every((item) => item.phase === UNSTEADY) ? UNSTEADY : down.every((item) => item.fatal) ? BROWSER_UNSUPPORTED : "Reconnecting" };
}

async function performAttentionAction(item: AttentionItem, action: AttentionAction): Promise<void> {
  if (action === "repair") {
    openRepairDialog(item.machineId);
    return;
  }
  if (action === "open_pr") {
    const url = attentionUrl(item);
    if (url) {
      window.open(url, "_blank", "noopener,noreferrer");
      return;
    }
  }
  if (item.session) {
    await openSession(item.machineId, item.session);
    return;
  }
  commitSelection({ machineId: item.machineId });
  render();
}

const fleetOps = new FleetOpsState();
const fleetAsked = new Map<string, number>();
const fleetAskedKey = (machineId: string, session: string, taskId: string): string => JSON.stringify([machineId, session, taskId]);
function fleetAskedFor(machineId: string | undefined, session: string | undefined): Map<string, number> {
  const asked = new Map<string, number>();
  if (!machineId || !session) return asked;
  for (const [key, at] of fleetAsked) {
    const [machine, owner, task] = JSON.parse(key) as [string, string, string];
    if (machine === machineId && owner === session) asked.set(task, at);
  }
  return asked;
}
let fleetHeaderPanel: FleetHeaderPanel | undefined;
const writeGrant = new WriteGrantState();
let writeGrantSession: string | undefined;
let fleetFocusNext: string | undefined;
let fleetUndoTimer: number | undefined;

function fleetAnnouncer(): HTMLElement {
  let region = document.querySelector<HTMLElement>("#fleet-ops-announcer");
  if (!region) {
    region = document.createElement("p");
    region.id = "fleet-ops-announcer";
    region.className = "sr-only";
    region.setAttribute("role", "status");
    region.setAttribute("aria-label", "Fleet results");
    document.body.append(region);
  }
  return region;
}

function fleetAnnounce(text: string, options: AnnounceOptions = {}): void {
  announceTo(fleetAnnouncer(), text, options);
}

function syncFleetSelection(): void {
  const key = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : "";
  if (!fleetOps.select(key)) return;
  fleetHeaderPanel = undefined; fleetFocusNext = undefined; revealedPhoneNotice = undefined;
  window.clearTimeout(fleetUndoTimer);
  document.getElementById("fleet-phone-undo")?.remove();
  fleetAnnounce("");
}

async function runFleetAction(rowKey: string, action: FleetAction): Promise<void> {
  const machineId = selectedMachineId;
  const session = selectedSession;
  const connection = machineId ? connections.get(machineId) : undefined;
  if (!machineId || !session || !connection) return;
  syncFleetSelection();
  const epoch = fleetOps.selectionEpoch;
  const result = await runFleetOperation(fleetOps, rowKey, action, (request) => connection.operation(session, request), () => {
    fleetAnnounce(action.progress);
    fleetFocusNext = `${rowKey}:progress`;
    renderStatus(statuses.get(sessionKey(machineId, session)));
  });
  if (result === "succeeded") countUsage("fleet.operation");
  if (!result || fleetOps.selectionEpoch !== epoch || selectedMachineId !== machineId || selectedSession !== session) return;
  if (result === "succeeded") {
    if (action.request.op.kind === "request_merge") fleetAsked.set(fleetAskedKey(machineId, session, String(action.request.op.task_id)), Date.now());
    fleetFocusNext = action.inverse && fleetOps.undo ? "undo" : rowKey.startsWith("agent:") ? `${rowKey}:trigger` : undefined;
    window.clearTimeout(fleetUndoTimer);
    if (fleetOps.undo || fleetOps.result) fleetUndoTimer = window.setTimeout(() => { if (selectedMachineId && selectedSession) renderStatus(statuses.get(sessionKey(selectedMachineId, selectedSession))); }, UNDO_WINDOW_MS + 50);
  } else {
    fleetFocusNext = `${rowKey}:note`;
  }
  fleetAnnounce(fleetOps.announcement);
  renderStatus(statuses.get(sessionKey(machineId, session)));
  void loadStatus(machineId, session);
}

function fleetOpsContext(status: Record<string, unknown>): FleetOpsViewContext | undefined {
  const machine = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  if (!machine || !selectedSession) return undefined;
  const rerender = (focus?: string) => { fleetFocusNext = focus; renderStatus(status); };
  const epics = (status.epics as ReleaseEpic[] | undefined) ?? [];
  const session = sessions.get(machine.id)?.find(session => session.name === selectedSession);
  const agents = (status.agents as FleetAgent[] | undefined) ?? [];
  const supervisors = [session?.supervisor, ...agents.filter(agent => agent.name === session?.supervisor).map(agent => agent.id)].filter((name): name is string => Boolean(name));
  const currentEpic = typeof status.focused_epic === "string" ? status.focused_epic : (((status.epics as any[]) ?? []).find((epic) => epic?.focused)?.id ?? null);
  const tasks = [...((status.tasks_in_progress as any[]) ?? []), ...((status.tasks_ready as any[]) ?? [])] as FleetTask[];
  const menuFocus = (key: string, trigger: string, opening: boolean, enter?: "first" | "last") => opening && enter ? `${key}:${enter}-item` : trigger;
  return {
    state: fleetOps,
    phone: phoneLayout(),
    scopes: machine.scopes,
    origin: location.origin,
    now: Date.now(),
    agents: ((status.agents as any[]) ?? []) as FleetAgent[],
    tasks,
    epics,
    supervisors,
    currentEpic,
    asked: fleetAskedFor(selectedMachineId, selectedSession),
    relative: (at) => { const label = relativeTimestamp(at); return label === "now" ? "just now" : `${label} ago`; },
    on: {
      toggleMenu: (rowKey, enter, forceOpen) => {
        const opening = fleetOps.menuFor !== rowKey;
        if (opening || !forceOpen) fleetOps.toggleMenu(rowKey);
        rerender(menuFocus(rowKey, `${rowKey}:trigger`, opening || !!forceOpen, enter));
      },
      choose: (rowKey, action) => {
        const run = fleetOps.choose(rowKey, action);
        if (rowKey === "header") fleetHeaderPanel = undefined;
        if (run) void runFleetAction(rowKey, run);
        else rerender(`${rowKey}:cancel`);
      },
      confirm: () => { const rowKey = fleetOps.confirm?.rowKey; const run = fleetOps.confirmed(); if (rowKey && run) void runFleetAction(rowKey, run); },
      cancelConfirm: () => { const sheet = openFleetSheet(); if (sheet) { dismissModal(sheet); return; } const rowKey = fleetOps.confirm?.rowKey; fleetOps.cancelConfirm(); rerender(rowKey ? `${rowKey}:trigger` : undefined); },
      openPreview: (rowKey, task) => { fleetOps.openPreview(rowKey, task); rerender(`${rowKey}:preview-cancel`); },
      sendMerge: (rowKey, task) => { fleetOps.closeMenus(); void runFleetAction(rowKey, fleetMergeAction(task)); },
      closePanels: () => { if (phoneLayout()) { dismissFleetPanel(); return; } const rowKey = fleetOps.preview?.rowKey ?? fleetOps.assignFor; fleetOps.closeMenus(); fleetHeaderPanel = undefined; rerender(rowKey ? `${rowKey}:ask` : undefined); },
      toggleAssign: (rowKey, enter, forceOpen) => {
        const opening = fleetOps.assignFor !== rowKey || !!forceOpen;
        fleetOps.closeMenus(); fleetOps.assignFor = opening ? rowKey : undefined;
        rerender(opening && phoneLayout() ? `${rowKey}:search` : menuFocus(rowKey, `${rowKey}:assign`, opening, enter));
      },
      toggleHeader: (panel, enter, forceOpen) => {
        fleetOps.closeMenus();
        fleetHeaderPanel = fleetHeaderPanel === panel && !forceOpen ? undefined : panel;
        const grantKey = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
        if (fleetHeaderPanel === "grant" && writeGrantSession !== grantKey) { writeGrant.reset(tasks); writeGrantSession = grantKey; }
        rerender(fleetHeaderPanel === "focus" ? phoneLayout() ? "header:search" : menuFocus("header", "header:focus", true, enter) : fleetHeaderPanel === "add" ? "header:add-go" : fleetHeaderPanel === "grant" ? "header:grant-task" : `header:${panel}`);
      },
      undo: () => { const run = fleetOps.takeUndo(Date.now()); if (run) void runFleetAction(run.request.op.kind === "assign_task" ? `task:${String(run.request.op.task_id)}` : run.request.op.kind === "focus_epic" ? "header" : `agent:${String(run.request.op.worker)}`, run); },
      openPairedMachines: openMachineRegister,
      dismissNotice: () => rerender(progressSheetOpen() ? "header:add" : "phone-notice-dismiss"),
    },
    writeAccess: {
      state: writeGrant,
      tasks,
      where: phoneLayout() ? conversationWhere() || undefined : undefined,
      on: {
        reviewed: () => rerender("header:grant-go"),
        cancel: () => { const opener = writeGrant.stage === "confirm-revoke" ? "header:grant-revoke" : "header:grant-review"; writeGrant.cancel(); rerender(opener); },
        confirm: () => { void runWriteGrant(); },
      },
    },
  };
}

async function runWriteGrant(): Promise<void> {
  const machineId = selectedMachineId;
  const session = selectedSession;
  const connection = machineId ? connections.get(machineId) : undefined;
  if (!machineId || !session || !connection) return;
  const kind = writeGrant.stage === "confirm-revoke" ? "revoke" : "grant";
  const sending = sendWriteGrant(writeGrant, (body) => connection.writeGrant(session, body), kind);
  fleetFocusNext = "header:grant-go";
  renderStatus(statuses.get(sessionKey(machineId, session)));
  await sending;
  if (kind === "grant" && writeGrant.result?.tone === "ok") countUsage("write-grant");
  if (writeGrant.result) fleetAnnounce(writeGrant.result.text, { repeat: true });
  if (selectedMachineId !== machineId || selectedSession !== session) return;
  fleetFocusNext = focusAfterResult(writeGrant, kind);
  renderStatus(statuses.get(sessionKey(machineId, session)));
  void loadStatus(machineId, session);
}

function placeFleetUndo(): void {
  const region = document.getElementById("fleet-ops-announcer");
  if (region) (progressSheetOpen() ? document.querySelector(".conversation-context") ?? document.body : document.body).append(region);
  const undo = document.getElementById("fleet-phone-undo");
  if (!undo) return;
  if (!phoneLayout()) { undo.remove(); return; }
  undo.hidden = attentionSheetOpen;
  const rail = progressSheetOpen() ? document.querySelector(".conversation-context") : null;
  const parent = rail ?? document.getElementById("conversation-composer-slot");
  if (parent && undo.parentElement !== parent) {
    if (rail) parent.append(undo); else parent.prepend(undo);
  }
}
function fleetPanelOpener(): string | undefined {
  const row = fleetOps.confirm?.rowKey ?? fleetOps.menuFor ?? fleetOps.assignFor ?? fleetOps.preview?.rowKey;
  return row ? phoneLayout() || row.startsWith("agent:") ? `${row}:trigger` : `${row}:${fleetOps.assignFor ? "assign" : "ask"}` : fleetHeaderPanel ? `header:${fleetHeaderPanel}` : undefined;
}
function openFleetSheet(root: ParentNode = document): HTMLDialogElement | null {
  return root.querySelector<HTMLDialogElement>("dialog.fleet-action-sheet[open]");
}
function redrawFleetStatus(): void {
  renderStatus(selectedMachineId && selectedSession ? statuses.get(sessionKey(selectedMachineId, selectedSession)) : undefined);
}
function dismissFleetPanel(redraw = true): void {
  const sheet = redraw ? openFleetSheet() : null;
  if (sheet) { dismissModal(sheet); return; }
  const opener = fleetPanelOpener();
  fleetOps.closeMenus(); fleetOps.cancelConfirm(); fleetHeaderPanel = undefined;
  if (redraw) { fleetFocusNext = opener; redrawFleetStatus(); }
}
function leaveFleetSheet(): void {
  fleetOps.closeMenus(); fleetOps.cancelConfirm(); fleetHeaderPanel = undefined;
  document.querySelector<HTMLElement>("#status-view")?.removeAttribute("data-signature");
  redrawFleetStatus();
}

function fleetMergeAction(task: FleetTask): FleetAction {
  return requestMergeActionFor(task);
}

function fleetOpsSignature(): string {
  return JSON.stringify([fleetOps.menuFor, fleetOps.confirm?.action.id, fleetOps.confirm?.rowKey, fleetOps.preview?.rowKey, fleetOps.assignFor, [...fleetOps.pending].map(([key, action]) => [key, action.id]), [...fleetOps.notes], fleetOps.currentUndo(Date.now())?.label, fleetHeaderPanel, writeGrant.stage, writeGrant.result?.text, [...fleetAskedFor(selectedMachineId, selectedSession)].map(([id, at]) => [id, relativeTimestamp(at)])]);
}

let teamOpenKey: string | undefined;
let teamModule: typeof import("./team-view") | undefined;
let teamLoading: Promise<void> | undefined;
let teamLoadFailed = false;
let teamClock: number | undefined;
function syncTeamView(status?: Record<string, unknown>, stale?: string): void {
  const panel = document.querySelector<HTMLElement>("#team-panel");
  const conversation = document.querySelector<HTMLButtonElement>("#conversation-tab");
  const team = document.querySelector<HTMLButtonElement>("#team-tab");
  const key = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
  if (teamOpenKey !== key) teamOpenKey = undefined;
  const opened = Boolean(key && teamOpenKey === key);
  window.clearInterval(teamClock); teamClock = undefined;
  if (!panel || !conversation || !team) return;
  panel.hidden = !opened;
  const select = (wantTeam: boolean): void => {
    if (wantTeam && teamOpenKey !== key) countUsage("team.open");
    teamOpenKey = wantTeam ? key : undefined;
    syncTeamView(status, stale);
    renderConversationList();
    (wantTeam ? team : conversation).focus();
    scheduleConversationLayout();
  };
  const tablist = conversation.closest<HTMLElement>('[role="tablist"]')!;
  markSelectedTab(tablist, opened ? team : conversation);
  bindTablist(tablist, "automatic", tab => { if (tab === team) teamLoadFailed = false; select(tab === team); });
  document.querySelector(".conversation-main")?.classList.toggle("team-open", opened);
  if (!opened) return;
  if (!teamModule) {
    panel.textContent = teamLoadFailed ? "Couldn’t open Team. Select Team to retry." : "Loading Team…";
    if (!teamLoading && !teamLoadFailed) {
      teamLoading = import("./team-view").then(module => { teamModule = module; }).catch(() => { teamLoadFailed = true; }).finally(() => {
        teamLoading = undefined;
        render();
      });
    }
    return;
  }
  const session = selectedMachineId ? sessions.get(selectedMachineId)?.find(item => item.name === selectedSession) : undefined;
  const agents = (status?.agents as FleetAgent[]) ?? [];
  const tasks = [...new Map([...((status?.tasks_in_progress as ProgressTask[]) ?? []), ...((status?.tasks_ready as ProgressTask[]) ?? [])].map(task => [task.id, task])).values()];
  const project = selectedProjectKey();
  teamModule.renderTeam(panel, {
    roster: session?.workers, supervisor: session?.supervisor, agents, tasks,
    epics: (status?.epics as ReleaseEpic[]) ?? [], focused: typeof status?.focused_epic === "string" ? status.focused_epic : null,
    supervisors: [session?.supervisor, ...agents.filter(agent => agent.name === session?.supervisor).map(agent => agent.id)].filter((name): name is string => Boolean(name)),
    actions: operatorActions(key ? conversationHistories.get(key) : undefined),
    stale: statusFailures.has(key!) ? "Staffing update failed. Showing the last state received." : stale,
    unavailable: session?.ended ? "This session has ended." : !status ? statusFailures.has(key!) ? "Couldn’t load staffing." : "Waiting for project status…" : undefined,
    crown: projectCrown(conversationRows.filter(row => sessionProjectKey(row) === project)),
  }, requestId => {
    select(false);
    const history = key ? conversationHistories.get(key) : undefined;
    for (const thread of document.querySelectorAll(".conversation-reading.thread")) thread.dispatchEvent(new CustomEvent("conversation-reveal-turn", { detail: { history, notificationId: requestId } }));
  });
  if (statusFailures.has(key!)) {
    const retry = document.createElement("button"); retry.type = "button"; retry.textContent = "Retry staffing";
    retry.onclick = () => { if (selectedMachineId && selectedSession) void loadStatus(selectedMachineId, selectedSession); };
    if (!panel.querySelector("[data-team-retry]")) { retry.dataset.teamRetry = ""; panel.append(retry); }
  }
  teamClock = window.setInterval(() => { if (panel.isConnected && !panel.hidden) teamModule?.updateTeamElapsed(panel); }, 30_000);
}

function liveEpicsModel(train: string | undefined) {
  const project = selectedProjectKey();
  const sources: EpicSessionProgress[] = [];
  const pending = new Set<string>();
  const failed = new Map<string, number | undefined>();
  const labels = new Set<string>();
  for (const { machineId, session } of epicSessions()) {
    const machine = machines.get(machineId);
    if (!machine) continue;
    labels.add(machine.label);
    const key = sessionKey(machineId, session.name);
    const status = statuses.get(key);
    const stale = statusFailures.has(key) || session.stale === true || session.unreachable === true
      || connectionStates.get(machineId)?.phase !== "live" || connectionStates.get(machineId)?.degraded === true;
    const peer = machineId !== selectedMachineId;
    if (peer && !status && statusPending.has(key)) pending.add(machine.label);
    if (peer && stale) failed.set(machine.label, Math.max(failed.get(machine.label) ?? 0, statusReceivedWall.get(key) ?? 0) || undefined);
    if (!status) continue;
    sources.push({ project: epicProjectKey(machineId, session),
      machine: machineId, machineLabel: machine.label, session: session.name, supervisor: session.supervisor,
      roster: session.workers, agents: (status.agents as FleetAgent[]) ?? [],
      tasks: [...((status.tasks_in_progress as ProgressTask[]) ?? []), ...((status.tasks_ready as ProgressTask[]) ?? [])],
      authoritative: machineId === selectedMachineId && session.name === selectedSession,
      release_scope: status.release_scope as ReconciledReleaseScope | undefined,
      epics: (status.epics as ReleaseEpic[]) ?? [], received: statusReceivedAt.get(key) ?? 0, stale,
    });
  }
  const reconciled = releaseSnapshots(sources);
  for (const source of reconciled) if (source.stale && source.machine !== selectedMachineId) failed.set(source.machineLabel, statusReceivedWall.get(sessionKey(source.machine, source.session)));
  const { live, quiet } = project ? projectEpics(reconciled, project, train) : { live: [], quiet: 0 };
  return { project: project ?? "", live, quiet, multiMachine: labels.size > 1, pending: [...pending], failed: [...failed].map(([label, at]) => ({ label, at })) };
}

function renderStatus(status?: Record<string, unknown>): void {
  const container = document.querySelector<HTMLElement>("#status-view");
  if (!container) return;
  const phone = phoneLayout();
  if (phone && !progressSheetOpen() && !timelineWorker && !fleetFocusNext
    && !fleetOps.pending.size && !fleetOps.notes.size && !fleetOps.undo
    && !document.getElementById("fleet-phone-undo")) return;
  const machine = selectedMachineId ? machines.get(selectedMachineId) : undefined;
  const session = selectedMachineId && selectedSession ? sessions.get(selectedMachineId)?.find(item => item.name === selectedSession) : undefined;
  const statusEpics = ((status?.epics as ReleaseEpic[]) ?? []).filter(epic => typeof epic?.id === "string");
  const statusAgents = (status?.agents as FleetAgent[]) ?? [];
  const statusTasks = [...new Map([...((status?.tasks_in_progress as ProgressTask[]) ?? []), ...((status?.tasks_ready as ProgressTask[]) ?? [])].map(task => [task.id, task])).values()];
  const train = status ? releaseProgress(statusEpics, typeof status.focused_epic === "string" ? status.focused_epic : null, statusTasks,
    [session?.supervisor, ...statusAgents.filter(agent => agent.name === session?.supervisor).map(agent => agent.id)].filter((name): name is string => Boolean(name))) : undefined;
  const liveEpics = liveEpicsModel(train?.id);
  const remote = selectedMachineId && session ? remoteWorkers(selectedMachineId, session) : [];
  const signature = JSON.stringify([liveEpics, remote, phone, progressSheetOpen(), selectedMachineId, selectedSession, session?.ended, session?.workers, status ?? null, machine?.scopes ?? null, selectedMachineId && selectedSession ? sessionSummaries.get(sessionKey(selectedMachineId, selectedSession)) ?? null : null, statusPending.size, allProgressTasks.has(`${selectedMachineId}:${selectedSession}`), fleetOpsSignature(), selectedMachineId ? machineInfo.get(selectedMachineId)?.previews ?? null : null]);
  if (container.dataset.signature === signature && container.isConnected && fleetFocusNext === undefined) return;
  container.dataset.signature = signature;
  syncFleetSelection();
  container.onkeydown = (event) => {
    if (event.defaultPrevented || event.key !== "Escape" || !container.querySelector(".fleet-ops-confirm, .fleet-ops-preview, .fleet-ops-panel")) return;
    event.preventDefault(); event.stopPropagation();
    if (fleetHeaderPanel === "grant" && (writeGrant.stage === "confirm-grant" || writeGrant.stage === "confirm-revoke")) {
      const opener = writeGrant.stage === "confirm-revoke" ? "header:grant-revoke" : "header:grant-review";
      writeGrant.cancel();
      fleetFocusNext = opener;
      renderStatus(selectedMachineId && selectedSession ? statuses.get(sessionKey(selectedMachineId, selectedSession)) : undefined);
      return;
    }
    dismissFleetPanel();
  };
  const undoFocused = document.activeElement instanceof HTMLElement && document.activeElement.dataset.fleetFocus === "undo";
  const hadFocus = document.activeElement instanceof HTMLElement && (container.contains(document.activeElement) || document.activeElement.closest("#fleet-phone-undo")) ? document.activeElement.dataset.fleetFocus : undefined;
  const priorTriggers = [...container.querySelectorAll<HTMLElement>('[data-fleet-focus$=":trigger"]')].map((node) => node.dataset.fleetFocus ?? "");
  const priorSheet = openFleetSheet(container);
  if (priorSheet) closeModal(priorSheet, { restoreFocus: false });
  container.replaceChildren();
  contextProgress = false;
  const restoreFocus = (): void => {
    const asked = fleetFocusNext !== undefined;
    const want = fleetFocusNext ?? (undoFocused ? "undo" : hadFocus);
    fleetFocusNext = undefined;
    if (!want) return;
    const edge = want.match(/:(first|last)-item$/)?.[1];
    const findControl = (key: string) => [...(phoneLayout() ? document : container).querySelectorAll<HTMLElement>(`[data-fleet-focus="${CSS.escape(key)}"]`)].find((node) => node.getClientRects().length > 0);
    const rowKey = edge ? want.replace(/:(first|last)-item$/, "") : "";
    const entries = edge ? [...container.querySelectorAll<HTMLElement>(`[data-fleet-focus^="${CSS.escape(rowKey)}:item:"]:not([hidden])`)] : [];
    const target = edge ? entries.at(edge === "first" ? 0 : -1) ?? findControl(rowKey === "header" ? "header:focus" : `${rowKey}:${rowKey.startsWith("agent:") || phoneLayout() ? "trigger" : "assign"}`) : findControl(want);
    if (target) {
      target.focus({ preventScroll: !asked });
      const receipt = want.startsWith("header:grant") ? container.querySelector<HTMLElement>(".write-grant-result") : null;
      if (receipt) { receipt.scrollIntoView({ block: "nearest" }); target.scrollIntoView({ block: "nearest" }); }
      return;
    }
    if (want === "undo") {
      const fallback = progressSheetOpen() || !phoneLayout() ? container.querySelector<HTMLElement>('[data-fleet-focus="header:add"]') : document.querySelector<HTMLElement>("#conversation-fleet");
      fallback?.focus(); return;
    }
    if (phoneLayout() && !progressSheetOpen()) { focusConversationAction(document, "conversation-fleet"); return; }
    const at = priorTriggers.indexOf(`${want.slice(0, want.lastIndexOf(":"))}:trigger`);
    if (at < 0) return;
    const alive = (key: string) => container.querySelector<HTMLElement>(`[data-fleet-focus="${CSS.escape(key)}"]`);
    const neighbour = priorTriggers.slice(at + 1).map(alive).find(Boolean);
    const result = container.querySelector<HTMLElement>('[data-fleet-focus="result"]');
    if (neighbour) { neighbour.focus({ preventScroll: false }); result?.scrollIntoView({ block: "nearest" }); neighbour.scrollIntoView({ block: "nearest" }); return; }
    if (result) { result.focus({ preventScroll: false }); return; }
    container.tabIndex = -1;
    container.focus({ preventScroll: false });
  };
  if (session?.ended) {
    contextProgress = true;
    const receipt = document.createElement("article"); receipt.className = "status-row session-ended-status";
    const title = document.createElement("strong"); title.textContent = "Session ended";
    const summary = document.createElement("p"); summary.textContent = sessionEndSummary(session.ended);
    receipt.append(title, summary);
    for (const [label, names] of [["Stopped", session.ended.workers_stopped], ["Still alive", session.ended.orphans], ["Stop not verified", session.ended.unverified ?? []]] as const) {
      if (!names.length) continue;
      const row = document.createElement("p"); row.textContent = `${label}: ${names.join(", ")}`;
      if (label !== "Stopped") row.className = "session-end-orphans";
      receipt.append(row);
    }
    container.append(receipt);
    return;
  }
  if (!status) {
    container.textContent = selectedSession ? "Waiting for project status…" : "Open a session for project status.";
    contextProgress = Boolean(selectedMachineId && selectedSession && statusPending.has(sessionKey(selectedMachineId, selectedSession)));
    return;
  }
  const summary = selectedMachineId && selectedSession ? sessionSummaries.get(sessionKey(selectedMachineId, selectedSession)) : undefined;
  if (summary) {
    const row = document.createElement("article");
    row.className = "status-row session-summary-status";
    row.title = summary.description;
    row.innerHTML = `<span class="session-summary-title">${escapeHtml(summary.title)}</span><span class="phase-chip phase-${escapeHtml(summary.phase)}">${escapeHtml(summary.phase)}</span><small class="session-summary-description">${escapeHtml(summary.description)}</small>`;
    container.append(row);
  }
  const agents = statusAgents;
  const tasks = statusTasks;
  const epics = statusEpics;
  const focusedEpic = typeof status.focused_epic === "string" ? status.focused_epic : null;
  const supervisorNames = [session?.supervisor, ...agents.filter(agent => agent.name === session?.supervisor).map(agent => agent.id)].filter((name): name is string => Boolean(name));
  const release = train;
  const workers = workerProgress(session?.workers, agents, tasks, session?.supervisor);
  const trainTasks = release ? tasks.filter(task => task.epic_id === release.id && task.delivery_state !== "merged") : [];
  const trainState = (label: string) => trainTasks.filter(task => statusLabel(task.status) === label).length;
  const trainCounts = release ? displayCounts(release, tasks.filter(task => task.epic_id === release.id)) : undefined;
  const lead: HTMLElement[] = [releaseHeader(document, release && trainCounts ? { ...release, counts: trainCounts } : release, release ? { building: trainState("In progress"), parked: trainState("Awaiting merge"), blocked: trainState("Blocked"),
    workers: workers.filter(worker => trainTasks.some(task => task.id === worker.currentTask)).length } : undefined)];
  const ops = fleetOpsContext(status);
  const epicSection = liveEpicsSection(document, { ...liveEpics, explorerHref: explorerBase ? explorerUrl(explorerBase, session?.cloud_project_id) : null,
    retry: () => { for (const id of machines.keys()) refreshEpicSessions(id, true); } });
  if (epicSection) lead.push(epicSection);
  container.prepend(...lead);
  const identifier = (value: unknown): HTMLSpanElement => {
    const span = document.createElement("span");
    span.className = "status-identifier";
    span.textContent = String(value);
    return span;
  };
  const chip = (value: unknown): HTMLSpanElement => {
    const span = document.createElement("span");
    span.className = `status-chip status-chip--${statusClass(value)}`;
    span.dataset.testid = "status-chip";
    span.textContent = statusLabel(value);
    return span;
  };
  const sectionLabel = (text: string, count: number): HTMLParagraphElement => {
    const label = document.createElement("p");
    label.className = "status-section-label";
    label.textContent = `${text} · ${count}`;
    return label;
  };
  let revealPhoneNotice = false;
  if (ops) {
    fleetAnnouncer();
    document.getElementById("fleet-phone-undo")?.remove();
    const phoneConversation = phoneLayout();
    const offer = fleetOps.currentUndo(ops.now);
    const dismissedUndo = Boolean(offer && phoneConversation && fleetOps.phoneNoticeDismissed(offer));
    if (dismissedUndo && progressSheetOpen()) { const inSheet = undoBar(document, { ...ops, phone: false }); if (inSheet) container.append(inSheet); }
    const undo = offer && !dismissedUndo ? undoBar(document, { ...ops, phone: phoneConversation })
      : offer ? undefined
      : !phoneConversation && fleetOps.currentResult(ops.now) ? resultBar(document, ops)
        : phoneConversation ? phoneFleetNotice(document, ops) : undefined;
    if (undo && phoneConversation) {
      const identity = offer ?? [...fleetOps.pending.values()].at(-1) ?? [...fleetOps.notes.values()].at(-1);
      revealPhoneNotice = Boolean(identity && identity !== revealedPhoneNotice);
      revealedPhoneNotice = identity;
      undo.id = "fleet-phone-undo"; undo.dataset.testid = "fleet-phone-undo"; document.body.append(undo); placeFleetUndo();
    } else {
      revealedPhoneNotice = undefined;
      if (undo) container.append(undo);
    }
    container.append(headerControls(document, ops, fleetHeaderPanel));
  }
  const workerCount = workers.length + remote.length;
  if (workerCount) container.append(sectionLabel("Workers", workerCount));
  for (const worker of workers) {
    const row = document.createElement("article"); row.className = "status-row status-agent"; row.dataset.testid = "status-agent";
    const line = document.createElement("div"); line.className = "status-line";
    const metadata = worker.agent as (FleetAgent & { liveness?: string; latest_activity?: { created_at_rfc3339?: string } }) | undefined;
    const avatar = document.createElement("template");
    avatar.innerHTML = providerAvatarMarkup({ harness: metadata?.harness, fallback: avatarLetters(worker.name), size: "lane" });
    const name = identifier(worker.name);
    line.append(avatar.content, name, chip(workerState(worker, tasks)));
    row.append(line);
    if (ops && worker.agent) row.append(agentControls(document, ops, worker.agent));
    if (selectedMachineId && selectedSession && worker.name !== session?.supervisor) {
      const machineId = selectedMachineId, sessionName = selectedSession;
      name.replaceWith(workerTimelineButton(document, worker.name, () => openWorkerTimeline(machineId, sessionName, worker.name)));
    }
    row.append(workerTaskLine(document, worker));
    const activity = document.createElement("small"); activity.className = "status-last-activity";
    const at = metadata?.latest_activity?.created_at_rfc3339 ? Date.parse(metadata.latest_activity.created_at_rfc3339) : NaN;
    activity.textContent = Number.isFinite(at) ? `Last activity ${new Date(at).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit", hour12: true })}` : "Last activity not reported";
    row.append(activity);
    container.append(row);
  }
  for (const worker of remote) {
    const row = document.createElement("article");
    row.className = "status-row status-agent";
    row.append(identifier(worker.name), chip(worker.host));
    container.append(row);
  }
  const scopeKey = `${selectedMachineId}:${selectedSession}`;
  const showAll = allProgressTasks.has(scopeKey);
  const filter = document.createElement("button"); filter.type = "button"; filter.className = "progress-filter";
  filter.textContent = showAll ? "Supervisor tasks" : "All tasks";
  filter.dataset.fleetFocus = "tasks:filter";
  filter.onclick = () => { if (showAll) allProgressTasks.delete(scopeKey); else allProgressTasks.add(scopeKey); renderStatus(status); };
  container.append(filter);
  const groups = taskGroups(tasks, epics, workers.map(worker => worker.name), showAll, supervisorNames, focusedEpic);
  for (const group of groups) {
    if (!group.tasks.length) continue;
    container.append(sectionLabel(group.label === "In progress" ? "Tasks in progress" : group.label, group.tasks.length));
    for (const task of group.tasks) {
      const row = document.createElement("article"); row.className = "status-row status-task"; row.dataset.testid = "status-task";
      row.dataset.progressTask = task.id;
      row.tabIndex = -1;
      const line = document.createElement("div"); line.className = "status-line";
      const taskChip = chip(task.delivery_state === "merged" ? "Merged, closing" : task.status);
      if (statusLabel(task.status) === "In progress" && task.delivery_state !== "merged") taskChip.textContent = "Task in progress";
      line.append(identifier(task.id), taskChip);
      const title = document.createElement("p"); title.className = "status-task-title"; title.textContent = String(task.title ?? "");
      row.append(line, title);
      const previewUrl = deliveryPreview(task, selectedMachineId ? machineInfo.get(selectedMachineId)?.previews : undefined, Date.now(), location.origin);
      if (previewUrl) {
        const link = document.createElement("a"); link.className = "status-preview-link"; link.href = previewUrl;
        link.target = "_blank"; link.rel = "noopener noreferrer"; link.textContent = "Preview this delivery";
        const which = document.createElement("span"); which.className = "sr-only"; which.textContent = ` for ${String(task.title ?? task.id)}`; link.append(which);
        row.append(link);
      }
      const controls = task.delivery_state === "merged" ? undefined : ops ? taskControls(document, ops, task) : undefined;
      if (controls) row.append(controls);
      container.append(row);
    }
  }
  if (!groups.some(group => group.tasks.length)) {
    const empty = document.createElement("p"); empty.className = "status-empty";
    empty.textContent = showAll ? "No tasks reported." : "No active tasks for this supervisor. All tasks opens the board.";
    container.append(empty);
  }
  contextProgress = Boolean(release) || Boolean(summary) || workerCount > 0 || tasks.length > 0;
  scheduleConversationLayout();
  if (!contextProgress) {
    const empty = document.createElement("p");
    empty.className = "status-empty";
    empty.textContent = "No agents or tasks reported for this session yet.";
    container.append(empty);
  }
  syncWorkerTimeline();
  if (phoneLayout()) presentFleetSheet(container, { leave: leaveFleetSheet, returnTo: fleetPanelOpener(), replaces: priorSheet });
  for (const popup of container.querySelectorAll<HTMLElement>("[data-fleet-menu-trigger]")) {
    const key = popup.dataset.fleetMenuTrigger!;
    const trigger = container.querySelector<HTMLElement>(`[data-fleet-focus="${CSS.escape(key)}"]`);
    if (!trigger) continue;
    watchMenu(popup, trigger, (restore) => {
      if (!popup.isConnected) return;
      fleetOps.closeMenus();
      if (key === "header:focus") fleetHeaderPanel = undefined;
      popup.remove();
      if (restore) trigger.focus({ preventScroll: true });
    });
  }
  restoreFocus();
  if (revealPhoneNotice && phoneLayout() && progressSheetOpen()) {
    document.getElementById("fleet-phone-undo")?.scrollIntoView({ block: "nearest" });
  }
}

function currentCommandPaletteMarkup(): string {
  const sessionCommands = [...machines.values()].flatMap((machine) => visibleSessions(machine.id).map((session) => {
    const current = machine.id === selectedMachineId && session.name === selectedSession;
    return sessionJumpCommandMarkup(machine, session, sessionSummaries.get(sessionKey(machine.id, session.name)), { current, needsYou: conversationNeedsYou(machine.id, session.name) });
  })).join("");
  paletteInfoItems = new Set(dismissableInfoItems(attention));
  return commandPaletteMarkup({
      sessionCommands,
      launch: launchAvailability(),
      pairing: Boolean(selectedMachineId && selectedSession && canCreatePairingLink(selectedMachineId)),
      quality: selectedMachineId && selectedSession ? conversationLabel(selectedMachineId, selectedSession) : undefined,
      info: { count: paletteInfoItems.size, machines: new Set([...paletteInfoItems].map((item) => item.machineId)).size },
      scheme: schemePreference(),
      colourway: colourwayPreference(),
      dormant: dormantCommandLabel(revealDormant),
    });
}

function openCommandPalette(event?: MouseEvent): void {
  const wasOpen = document.querySelector<HTMLDialogElement>("#command-palette")?.open === true;
  if (!wasOpen) {
    commandPaletteOpenedByTouch = touchActivation(event);
    const opener = event?.currentTarget ?? document.activeElement;
    commandPaletteOpener = opener instanceof HTMLElement && opener !== document.body ? opener : undefined;
  }
  commandPaletteOpen = true;
  if (!wasOpen) {
    document.querySelector("#command-palette")?.remove();
    const palette = appendDialog(currentCommandPaletteMarkup());
    openModal(palette, { opener: commandPaletteOpener ?? null, fallbackOpener: "#command-palette-toggle", focus: "#command-palette-query" });
    bindCommandPalette(palette);
  }
  if (wasOpen) document.querySelector<HTMLInputElement>("#command-palette-query")?.focus();
}

function globalShortcut(event: KeyboardEvent): void {
  if (tankKeydown(event)) return;
  const command = event.metaKey || event.ctrlKey;
  if (command && event.altKey && event.code === "Digit0") {
    event.preventDefault();
    event.stopPropagation();
    void themes.restoreDefault();
    return;
  }
  if (command && event.key.toLowerCase() === "k") {
    event.preventDefault();
    event.stopPropagation();
    const search = document.querySelector<HTMLInputElement>("#conversation-search");
    if (search && !commandPaletteOpen && document.activeElement !== search && search.getClientRects().length > 0) {
      search.focus();
      search.select();
      return;
    }
    openCommandPalette();
  }
}

function renderThemeChip(): void {
  const chip = document.querySelector<HTMLElement>("#theme-chip");
  if (!chip) return;
  const { look, canRevert, scenePaused } = themes.snapshot();
  paintThemeChip(chip, look, { open: openAppearance, tank: () => { enterTankMode(); }, ...(canRevert ? { revert: () => { void themes.revertPrevious(); } } : {}) }, scenePaused ? "scene paused" : undefined);
}

function bindEvents(): void {
  const attentionBadge = document.querySelector<HTMLButtonElement>("#conversation-attention");
  if (attentionBadge) attentionBadge.onclick = openAttentionSheet;
  const sheetClose = document.querySelector<HTMLButtonElement>(".conversation-context .context-sheet-close");
  if (sheetClose) sheetClose.onclick = () => {
    const host = sheetHost(document);
    if (host?.open) dismissModal(host); else closeContextSheet();
  };
  const fleetEntry = document.querySelector<HTMLButtonElement>("#conversation-fleet");
  if (fleetEntry) fleetEntry.onclick = openProgressSheet;
  const conversationBack = document.querySelector<HTMLButtonElement>("#conversation-back");
  if (conversationBack) conversationBack.onclick = () => {
    attentionSheetOpen = false;
    const opened = selectedMachineId && selectedSession ? sessionKey(selectedMachineId, selectedSession) : undefined;
    if (selectedMachineId) commitSelection({ machineId: selectedMachineId });
    render();
    queueMicrotask(() => returnToConversationRow(opened));
  };
  const moreMenu = document.querySelector<HTMLElement>("#conversation-more-menu");
  const more = document.querySelector<HTMLButtonElement>("#conversation-more");
  const commands = document.querySelector<HTMLButtonElement>("#conversation-commands");
  const showCommands = (enter?: "first" | "last", forceOpen?: boolean) => {
    const input = document.querySelector<HTMLTextAreaElement>("#message-text");
    if (input && commands) { bindSlashCommands(input); slashCommands?.palette.show(commands, enter, forceOpen); }
  };
  const showWorkToggle = document.querySelector<HTMLButtonElement>("#conversation-show-work");
  if (showWorkToggle) showWorkToggle.onclick = toggleShowWork;
  applyHeaderMenuLayout = undefined;
  if (moreMenu && more) {
    more.setAttribute("aria-controls", "conversation-more-menu supervisor-command-palette");
    moreMenu.popover = "manual";
    let list: ReturnType<typeof menuList> | undefined;
    let listEvents: AbortController | undefined;
    const phoneMenu = () => {
      showWorkToggle?.removeAttribute("aria-pressed");
      showWorkToggle?.setAttribute("role", "menuitemcheckbox");
      showWorkToggle?.setAttribute("aria-checked", String(workPicture.showWork));
      const events = listEvents ??= new AbortController();
      return list ??= menuList(moreMenu, { afterCheckboxEnter: () => close(true), signal: events.signal });
    };
    applyHeaderMenuLayout = () => {
      if (phoneLayout()) return;
      close(false);
      listEvents?.abort();
      listEvents = undefined;
      list = undefined;
      moreMenu.setAttribute("role", "group");
      for (const item of moreMenu.querySelectorAll("button")) { item.removeAttribute("role"); item.removeAttribute("tabindex"); }
      showWorkToggle?.removeAttribute("aria-checked");
      showWorkToggle?.setAttribute("aria-pressed", String(workPicture.showWork));
    };
    const open = () => moreMenu.matches(":popover-open");
    let stopWatching: (() => void) | undefined;
    const close = (restore: boolean) => {
      stopWatching?.();
      stopWatching = undefined;
      if (open()) moreMenu.hidePopover();
      if (restore) more.focus();
    };
    menuButton(more, false, (enter, forceOpen) => {
      if (!phoneLayout()) return;
      const navigation = phoneMenu();
      if (open()) { if (forceOpen) navigation.focus(enter); else close(true); return; }
      moreMenu.showPopover();
      navigation.refresh();
      stopWatching = watchMenu(moreMenu, more, close);
      if (enter) navigation.focus(enter);
    });
    moreMenu.addEventListener("toggle", () => { if (stopWatching && !open()) close(false); });
    moreMenu.addEventListener("click", (event) => {
      const item = (event.target as Element).closest("button");
      if (item && item !== showWorkToggle && open()) close(true);
    }, { capture: true });
  }
  if (commands) menuButton(commands, false, showCommands);
  bindControls();
  const interrupt = document.querySelector<HTMLButtonElement>("#conversation-interrupt");
  if (interrupt) interrupt.onclick = () => { void interruptSupervisor(); };
  const rawOutputToggle = document.querySelector<HTMLButtonElement>("#conversation-raw-output");
  if (rawOutputToggle) rawOutputToggle.onclick = openRawOutput;
  const compose = document.querySelector<HTMLButtonElement>("#compose-fab");
  if (compose) compose.onclick = () => {
    const row = conversationRows.find((candidate) => candidate.attention > 0) ?? conversationRows[0];
    if (!row) { openPairDialog(); return; }
    void openSession(row.machineId, row.session).then(() => queueMicrotask(() => document.querySelector<HTMLTextAreaElement>("#message-text")?.focus()));
  };
  const search = document.querySelector<HTMLInputElement>("#conversation-search");
  if (search) {
    search.oninput = () => { conversationSearchQuery = search.value; renderConversationList(); };
    search.onkeydown = (event) => {
      if (event.key === "Escape" && search.value) {
        event.preventDefault();
        event.stopPropagation();
        search.value = "";
        conversationSearchQuery = "";
        renderConversationList();
        return;
      }
      if (event.key === "ArrowDown") {
        const first = document.querySelector<HTMLButtonElement>("#conversation-list .conversation-row");
        if (first) { event.preventDefault(); first.focus(); }
        return;
      }
      if (event.key !== "Enter" || event.isComposing) return;
      const list = document.querySelector<HTMLElement>("#conversation-list");
      const target = list ? markConversationEnterTarget(list) : undefined;
      const row = target ? conversationRows.find((candidate) => candidate.key === target.dataset.threadKey) : undefined;
      if (!row) return;
      event.preventDefault();
      conversationSearchQuery = "";
      search.value = "";
      search.blur();
      const opened = openSession(row.machineId, row.session);
      if (window.matchMedia("(pointer: fine)").matches) focusJumpedComposer(opened);
      else landFocus([focusTargets.thread, focusTargets.conversationBack], { keep: true, nextTask: true, waitMs: 2_000 });
    };
  }

  const paletteToggle = document.querySelector<HTMLButtonElement>("#command-palette-toggle");
  if (paletteToggle) paletteToggle.onclick = openCommandPalette;
  renderThemeChip();
  const accountsToggle = document.querySelector<HTMLButtonElement>("#accounts-toggle");
  if (accountsToggle) accountsToggle.onclick = openAccounts;
  const guideToggle = document.querySelector<HTMLButtonElement>("#guide-toggle");
  if (guideToggle) guideToggle.onclick = openGuide;
  fireworkPicker.bind(document.querySelector<HTMLButtonElement>("#fireworks-toggle"));
  const newSession = document.querySelector<HTMLButtonElement>("#new-session-toggle");
  if (newSession) newSession.onclick = openLaunchSheet;
  const pairToggle = document.querySelector<HTMLButtonElement>("#pair-toggle");
  if (pairToggle) pairToggle.onclick = () => openPairDialog(pairToggle);
  for (const button of document.querySelectorAll<HTMLButtonElement>("#inbox-toggle, #empty-inbox")) button.onclick = () => { countUsage("inbox.open"); void openOperatorInbox(); };
  const skip = document.querySelector<HTMLButtonElement>("#skip-to-conversation");
  if (skip) skip.onclick = skipToConversation;
  for (const pair of document.querySelectorAll<HTMLButtonElement>("#empty-pair")) {
    pair.onclick = () => openPairDialog(pair);
  }
  bindSpeechComposer();
}

function bindCommandPalette(palette: HTMLDialogElement): void {
  const closePalette = () => {
    commandPaletteOpen = false;
    closeModal(palette);
  };
  bindModal(palette, { beforeDismiss: () => { commandPaletteOpen = false; } });
  document.querySelector<HTMLButtonElement>("#command-palette-close")!.onclick = () => { dismissModal(palette); };
  palette.onclose = () => {
    if (!palette.isConnected || palette.open) return;
    commandPaletteOpen = false;
    restoreSheetFocus();
  };
  const paletteQuery = document.querySelector<HTMLInputElement>("#command-palette-query")!;
  const paletteList = palette.querySelector<HTMLElement>(".palette-commands")!;
  paletteQuery.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || isComposingKey(event)) return;
    const target = markPaletteEnterTarget();
    if (!target) return;
    const row = target.getBoundingClientRect(), list = paletteList.getBoundingClientRect();
    if (row.top >= list.top - 1 && row.bottom <= list.bottom + 1) return;
    event.preventDefault();
    target.scrollIntoView({ block: "nearest" });
  });
  const paletteItems = menuList(paletteList, {
    selector: ".palette-command", entry: paletteQuery, preferred: () => markPaletteEnterTarget(), enterAction: "run",
  });
  const paletteAdvanced = palette.querySelector<HTMLDetailsElement>(".palette-advanced");
  const paletteRowShown = (command: HTMLElement) => !command.hidden && command.closest("details:not([open])") === null;
  paletteQuery.oninput = () => {
    const query = paletteQuery.value.trim().toLocaleLowerCase();
    const words = query.split(/\s+/).filter(Boolean);
    for (const command of palette.querySelectorAll<HTMLElement>(".palette-command")) {
      const searchable = `${command.dataset.searchLabel ?? command.textContent ?? ""} ${command.dataset.searchText ?? ""}`.toLocaleLowerCase();
      command.hidden = words.length > 0 && !words.every((word) => searchable.includes(word));
    }
    for (const group of palette.querySelectorAll<HTMLElement>(".palette-group")) {
      group.hidden = query.length > 0 && ![...group.querySelectorAll<HTMLElement>(".palette-command")].some((command) => !command.hidden);
    }
    if (paletteAdvanced) {
      const wanted = query.length > 0 && !paletteAdvanced.hidden;
      if (wanted && !paletteAdvanced.open) { paletteAdvanced.open = true; paletteAdvanced.dataset.autoOpened = "true"; }
      else if (!wanted && paletteAdvanced.dataset.autoOpened) { paletteAdvanced.open = false; delete paletteAdvanced.dataset.autoOpened; }
    }
    markPaletteEnterTarget()?.scrollIntoView({ block: "nearest" });
    const noMatch = palette.querySelector<HTMLElement>("#palette-no-match");
    if (noMatch) {
      const anyVisible = [...palette.querySelectorAll<HTMLElement>(".palette-command")].some((command) => !command.hidden);
      noMatch.hidden = query.length === 0 || anyVisible;
      noMatch.textContent = noMatch.hidden ? "" : `No commands or conversations match “${paletteQuery.value.trim()}”.`;
    }
  };
  const markPaletteEnterTarget = (): HTMLButtonElement | undefined => {
    const commands = [...palette.querySelectorAll<HTMLButtonElement>(".palette-command")];
    for (const command of commands) {
      const { paletteMachine, paletteSession } = command.dataset;
      if (paletteMachine === undefined || paletteSession === undefined) continue;
      if (conversationNeedsYou(paletteMachine, paletteSession)) command.dataset.paletteNeedsYou = "true"; else delete command.dataset.paletteNeedsYou;
    }
    const first = paletteEnterTarget(commands.filter((command) => paletteRowShown(command) && !command.disabled), paletteQuery.value);
    commands.forEach((command, index) => {
      command.id ||= `palette-command-${index}`;
      if (command === first) command.dataset.enterTarget = "true"; else delete command.dataset.enterTarget;
    });
    if (first) paletteQuery.setAttribute("aria-activedescendant", first.id); else paletteQuery.removeAttribute("aria-activedescendant");
    paletteItems.refresh(palette.contains(document.activeElement) ? document.activeElement as HTMLElement : undefined);
    return first;
  };
  markPaletteEnterTarget()?.scrollIntoView({ block: "nearest" });
  refreshPaletteEnterTarget = () => { if (palette.isConnected) markPaletteEnterTarget(); };
  if (paletteAdvanced) paletteAdvanced.ontoggle = () => { if (!paletteAdvanced.open) delete paletteAdvanced.dataset.autoOpened; markPaletteEnterTarget(); };
  for (const command of palette.querySelectorAll<HTMLButtonElement>("[data-palette-machine]")) {
    command.onclick = (event) => {
      commandPaletteOpen = false;
      closeModal(palette, { restoreFocus: false });
      const restored = document.activeElement;
      if (restored instanceof HTMLElement && isEditableElement(restored) && app.contains(restored)) restored.blur();
      const machineId = command.dataset.paletteMachine;
      const session = command.dataset.paletteSession;
      if (!machineId || !session) return;
      const opened = openSession(machineId, session);
      if (event.detail > 0 && !finePointerClick(event)) return;
      if (commandPaletteOpenedByTouch) {
        if (document.activeElement instanceof HTMLElement && isEditableElement(document.activeElement)) document.activeElement.blur();
        landFocus([focusTargets.thread, focusTargets.conversationBack], { keep: true, nextTask: true, waitMs: 2_000 });
        return;
      }
      focusJumpedComposer(opened);
    };
  }
  markAppearanceCommands(palette);
  for (const command of palette.querySelectorAll<HTMLButtonElement>("[data-palette-scheme]")) {
    command.onclick = () => {
      const next = command.dataset.paletteScheme as SchemePreference;
      if (next !== schemePreference()) countUsage("scheme.change");
      setScheme(next); markAppearanceCommands(palette); closePalette();
    };
  }
  for (const command of palette.querySelectorAll<HTMLButtonElement>("[data-palette-colourway]")) {
    command.onclick = () => { void themes.chooseColourway(command.dataset.paletteColourway as Colourway); markAppearanceCommands(palette); closePalette(); };
  }
  const paletteAppearance = palette.querySelector<HTMLButtonElement>("[data-palette-action='appearance']");
  if (paletteAppearance) paletteAppearance.onclick = () => { closePalette(); openAppearance(); };
  const paletteBroadcast = palette.querySelector<HTMLButtonElement>("[data-palette-action='broadcast']");
  if (paletteBroadcast) paletteBroadcast.onclick = () => { closePalette(); openBroadcast(); };
  const paletteGuide = palette.querySelector<HTMLButtonElement>("[data-palette-action='guide']");
  if (paletteGuide) paletteGuide.onclick = () => { closePalette(); openGuide(); };
  const paletteDefaultTheme = palette.querySelector<HTMLButtonElement>("[data-palette-action='default-theme']");
  if (paletteDefaultTheme) paletteDefaultTheme.onclick = () => { void themes.restoreDefault(); markAppearanceCommands(palette); closePalette(); };
  const paletteDormant = palette.querySelector<HTMLButtonElement>("[data-palette-action='dormant']");
  if (paletteDormant) paletteDormant.onclick = () => { closePalette(); setDormantRevealed(!revealDormant); };
  const paletteQuality = palette.querySelector<HTMLButtonElement>("[data-palette-action='quality']");
  if (paletteQuality) paletteQuality.onclick = () => { closePalette(); openQuality(); };
  const palettePairing = palette.querySelector<HTMLButtonElement>("[data-palette-action='pairing-link']");
  if (palettePairing) palettePairing.onclick = () => {
    const machineId = selectedMachineId, session = selectedSession;
    closePalette();
    if (machineId && session) createPairingLink(machineId, session);
  };
  const palettePairedMachines = palette.querySelector<HTMLButtonElement>("#palette-paired-machines");
  if (palettePairedMachines) palettePairedMachines.onclick = () => openMachineRegister();
  const paletteLaunch = palette.querySelector<HTMLButtonElement>("[data-palette-action='new-session']");
  if (paletteLaunch) paletteLaunch.onclick = () => { closePalette(); openLaunchSheet(); };
  const paletteDismiss = palette.querySelector<HTMLButtonElement>("[data-palette-action='dismiss-info']");
  if (paletteDismiss) paletteDismiss.onclick = () => { closePalette(); void acknowledgeAttentionGroup(dismissableInfoItems(attention).filter((item) => paletteInfoItems.has(item))); };
}

function bindPairDialog(): void {
  const pairForm = document.querySelector<HTMLFormElement>("#pair-form");
  const pairCancel = document.querySelector<HTMLButtonElement>("#pair-cancel");
  const pairClose = document.querySelector<HTMLButtonElement>("#pair-close");
  const pairEmail = document.querySelector<HTMLInputElement>("#pair-email");
  const pairDialog = document.querySelector<HTMLDialogElement>("#pair-dialog");
  if (pairDialog) bindPairBarRule(pairDialog);
  if (pairDialog) bindPairingDialogCancel(
    pairDialog,
    () => ({
      createInFlight: pairingCreateInFlight,
      exchangeInFlight: pairingExchangeInFlight,
      hasPendingPairing: pendingPairing !== null,
    }),
    cancelPendingPairing,
  );
  for (const copy of document.querySelectorAll<HTMLButtonElement>("#pair-dialog .pair-command-copy")) {
    copy.onclick = () => {
      const status = copy.parentElement?.querySelector<HTMLElement>(".pair-command-status");
      const say = (text: string) => { if (!status) return; status.textContent = ""; window.setTimeout(() => { status.textContent = text; }, 50); };
      void navigator.clipboard.writeText(copy.dataset.pairCommand ?? "")
        .then(() => { copy.textContent = "Copied"; say("Command copied"); })
        .catch(() => { copy.textContent = "Copy failed"; say("Copy failed — select the command and copy it"); })
        .finally(() => { window.setTimeout(() => { copy.textContent = "Copy command"; }, 2000); });
    };
  }
  const pairCopy = document.querySelector<HTMLButtonElement>("#pair-copy");
  if (pairCopy) pairCopy.onclick = () => {
    void navigator.clipboard.writeText(pairCopy.dataset.pairCommand ?? "")
      .then(() => toast("Command copied"))
      .catch(() => toast("Copy failed — type the command shown above", { failure: true }));
  };
  const pairShare = document.querySelector<HTMLButtonElement>("#pair-share");
  if (pairShare) pairShare.onclick = () => {
    const status = pairShare.parentElement?.querySelector<HTMLElement>(".pair-share-status");
    const say = (text: string) => { if (!status) return; status.textContent = ""; window.setTimeout(() => { status.textContent = text; }, 50); };
    void sendPairingCode(navigator, pairShare.dataset.shareText ?? "").then((outcome) => {
      if (outcome === "copied") { pairShare.textContent = "Copied — paste it to them"; say("Code copied. Paste it to whoever runs the machine."); }
      else if (outcome === "failed") { pairShare.textContent = "Copy failed"; say("Copy failed — read them the code shown above"); }
      if (outcome === "copied" || outcome === "failed") window.setTimeout(() => { pairShare.textContent = "Send the code"; }, 2500);
    });
  };
  if (pairCancel) pairCancel.onclick = cancelPendingPairing;
  if (pairClose) pairClose.onclick = () => {
    dismissModal(document.querySelector<HTMLDialogElement>("#pair-dialog")!);
  };
  const usePageOrigin = document.querySelector<HTMLButtonElement>("#pair-use-page-origin");
  if (usePageOrigin) usePageOrigin.onclick = () => {
    const url = document.querySelector<HTMLInputElement>('#pair-form input[name="url"]');
    if (!url) return;
    url.value = usePageOrigin.dataset.pageOrigin ?? "";
    pairingDraft = { ...pairingDraft, hubUrl: url.value };
    url.focus();
  };
  const pairCleanupRetry = document.querySelector<HTMLButtonElement>("#pair-cleanup-retry");
  if (pairCleanupRetry) pairCleanupRetry.onclick = () => { void retryPairingCleanup(); };
  if (pairEmail?.form) {
    pairEmail.oninput = () => { pairingDraft.email = pairEmail.value; };
    const feedback = fieldFeedback(pairEmail);
    const pairCreate = pairEmail.form.querySelector<HTMLButtonElement>("#pair-create");
    bindForm(pairEmail.form, () => {
      if (!pairCreate || pairCreate.disabled) return;
      if (pairEmail.validity.typeMismatch) {
        feedback.show("Enter an email address, or leave it blank.");
        return;
      }
      pairCreate.disabled = true;
      void startRelayPairing(pairEmail.value.trim()).then((created) => {
        if (!created) return;
        openPairDialog();
      }).catch((error) => {
        pairingStatus = error instanceof PairingRelayError ? error.message : "The pairing service is unavailable.";
        render();
        openPairDialog();
      });
    });
  }
  const pairFields = [...pairForm?.querySelectorAll<HTMLInputElement>("input[required]") ?? []];
  const pairFieldIssue = (field: HTMLInputElement): string | undefined => {
    if (field.validity.typeMismatch) return "Enter the machine’s full hub address.";
    if (field.value.trim()) return undefined;
    if (field.name === "url") return "Enter the machine’s hub address.";
    if (field.name === "label") return "Enter the machine’s name.";
    return field.name === "device" ? "Enter a name for this browser." : "Enter your name.";
  };
  for (const field of pairFields) fieldFeedback(field);
  if (pairForm) bindForm(pairForm, () => {
    if (pairingExchangeInFlight) return;
    for (const field of pairFields) {
      const issue = pairFieldIssue(field);
      if (!issue) continue;
      fieldFeedback(field).show(issue);
      return;
    }
    void pairMachine(pairForm).then((installed) => {
      if (!installed) return;
      const dialog = document.querySelector<HTMLDialogElement>("#pair-dialog");
      if (dialog) closeModal(dialog, { restoreFocus: false });
      const deadline = Date.now() + 3_000;
      const reland = (): void => {
        const active = document.activeElement;
        if (!active || active === document.body || !active.isConnected || active.closest("dialog:not([open])")) {
          for (const target of [focusTargets.thread, () => document.querySelector<HTMLElement>("#pair-toggle")]) {
            const element = target();
            if (element?.isConnected && element.getClientRects().length > 0) { element.focus(); break; }
          }
        }
        if (Date.now() < deadline) requestAnimationFrame(reland);
      };
      window.setTimeout(reland, 0);
    }).catch((error) => {
      if (error instanceof PairingExchangeError) return;
      toast(error instanceof Error ? error.message : "Pairing failed", { failure: true });
    });
  });
}

document.addEventListener("pointerdown", () => deferredRender.gestureStarted(), true);
// A lifted finger's click comes in a later task, after its focus change.
document.addEventListener("pointerup", (event) => { if (event.pointerType === "touch") deferredRender.touchEnded(); else deferredRender.gestureEnded(); }, true);
document.addEventListener("click", () => deferredRender.clicked(), true);
document.addEventListener("pointercancel", () => deferredRender.gestureCancelled(), true);
function inAppOrSheet(node: Node | null): boolean {
  return app.contains(node) || Boolean(sheetHost(document)?.contains(node));
}
function releaseDeferredRender(): void {
  // wait a task, not a microtask. A keyboard Tab dispatches
  // focusout before the next control has focus, so a microtask saw <body>,
  // rebuilt the shell with nothing to restore, and replaced the control Tab
  // was moving to: focus fell to <body> and the next Tab started from the
  // top of the page. Once focus has settled, the rebuild restores it.
  window.setTimeout(() => {
    const active = document.activeElement;
    if (isEditableElement(active) && inAppOrSheet(active)) return;
    if (active instanceof HTMLElement && active.closest("#command-palette[open]")) return;
    deferredRender.focusLeft();
  });
}
app.addEventListener("focusout", releaseDeferredRender);

app.addEventListener("click", (event) => { if (closeAppSwitcherAfterFollow(event.target)) countUsage("app-switch.explorer"); });

bindRichInspectionUsage(app);

app.addEventListener("click", (event) => {
  const link = artifactLinkFor(event.target);
  const artifactId = artifactIdFromHref(link?.getAttribute("href"));
  if (!link || !artifactId || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  event.preventDefault();
  const machineId = selectedMachineId;
  const session = selectedSession;
  const connection = machineId ? connections.get(machineId) : undefined;
  if (!machineId || !session || !connection) {
    toast("Open the conversation this file came from to view it.");
    return;
  }
  const localKey = `${machineId}:${artifactId}`;
  const onCard = link.matches("a.sheet");
  const machineLabel = machines.get(machineId)?.label ?? "that machine";
  const visual = link.matches("a.sheet") && link.dataset.mime !== undefined && isVisualPage({ mime: link.dataset.mime });
  void openArtifact({
    fetchView: visual
      ? async () => {
        const ticket = await visualPageView(machineId, session, artifactId);
        return ticket ? { ok: true, view: { artifact_id: artifactId, url: ticket.url } } : connection.visualPage(session, artifactId);
      }
      : () => link.closest(".turn.you") ? connection.artifactPreview(session, artifactId) : connection.artifactView(session, artifactId),
    openWindow: () => window.open("about:blank", "_blank"),
    notify: (message, result) => {
      if (artifactIsLocalOnly(result)) localOnlyArtifacts.add(localKey);
      else if (result?.ok) localOnlyArtifacts.delete(localKey);
      const restate = artifactFailureFollowsConnection(result) ? () => artifactOpenFailure(result, machineLabel, artifactMachineReach(machineId)) : undefined;
      if (onCard && setAttachmentNote(document, artifactId, message, { machineId, transient: !artifactFailureIsAboutTheFile(result), ...(restate ? { restate } : {}) }) > 0) return;
      toast(message, { failure: result?.ok === false });
    },
    machineLabel,
    machineLive: () => artifactMachineReach(machineId),
    knownLocalOnly: localOnlyArtifacts.has(localKey),
    fileName: link.querySelector(".fname")?.textContent?.trim() || undefined,
  }).then((opened) => { if (opened) setAttachmentNote(document, artifactId, undefined); });
});
const localOnlyArtifacts = new Set<string>();

const visualPageTickets = new Map<string, Promise<{ url: string; until: number } | undefined>>();

function visualPageView(machineId: string, session: string, artifactId: string): Promise<{ url: string; until: number } | undefined> {
  const key = `${machineId}\u0000${session}\u0000${artifactId}`;
  const held = visualPageTickets.get(key);
  const fresh = held?.then((ticket) => (ticket && ticket.until > Date.now() + 60_000 ? ticket : undefined));
  const minted = (fresh ?? Promise.resolve(undefined)).then(async (ticket) => {
    if (ticket) return ticket;
    const connection = connections.get(machineId);
    const result = connection ? await connection.visualPage(session, artifactId).catch(() => undefined) : undefined;
    if (!result?.ok) return undefined;
    const until = Date.parse(result.view.expires_at ?? "");
    return { url: result.view.url, until: Number.isFinite(until) ? until : Date.now() + 5 * 60_000 };
  });
  visualPageTickets.set(key, minted);
  void minted.then((ticket) => { if (!ticket && visualPageTickets.get(key) === minted) visualPageTickets.delete(key); });
  return minted;
}


window.addEventListener("keydown", globalShortcut, true);
function revealWaiting(key: string): FocusTarget {
  if (phoneLayout() && selectedMachineId && selectedSession) {
    if (sessionKey(selectedMachineId, selectedSession) === key && focusTargets.thread()?.getClientRects().length) return focusTargets.thread;
    attentionSheetOpen = false;
    commitSelection({ machineId: selectedMachineId });
    render();
  }
  if (conversationSearchQuery && !conversationList.waitingShortcut(key)) clearConversationSearch();
  return () => conversationList.waitingShortcut(key);
}

initTankMode({
  restored: (_reason, previous, conversation) => {
    if (conversation !== undefined) { queueMicrotask(() => { landFocus([revealWaiting(conversation)]); renderConversationList(); }); return; }
    renderConversationList();
    landFocus([
      () => previous instanceof HTMLElement && previous !== document.body ? previous : null,
      () => document.querySelector<HTMLElement>(".theme-chip-tank"), focusTargets.composer, focusTargets.thread,
      () => document.querySelector<HTMLElement>("#command-palette-toggle"),
    ]);
  },
});
window.addEventListener("resize", () => scheduleConversationLayout(), { passive: true });
phoneViewport.addEventListener("change", () => { applyHeaderMenuLayout?.(); render(); });
window.matchMedia(KEYBOARD_HINT_MEDIA_QUERY).addEventListener("change", () => {
  const search = document.querySelector<HTMLInputElement>("#conversation-search");
  if (search) search.placeholder = conversationSearchPlaceholder(keyboardHintOffered());
});
render(false);
void boot();

function pairedMachineRows(): PairedMachineRow[] {
  return orderPairedMachines([...machines.values()].map(machine => {
    const state = machineFooterConnection(machine.id);
    const updated = fleetCatalogUpdatedAt.get(machine.id);
    const fresh = Date.now() < (catalogExpiresAt.get(machine.id) ?? Infinity);
    return { id: machine.id, label: machine.label, address: new URL(machine.baseUrl).host,
      connection: state?.phase === "live" && !state.degraded && fresh ? "Connected" : fleetConnectionLabel(state, machine.id) === "Live" ? "Reconnecting" : fleetConnectionLabel(state, machine.id),
      connected: state?.phase === "live" && !state.degraded && fresh,
      everConnected: lastLiveAt.has(machine.id),
      connectionState: state,
      ...(state?.networkAccessHelp ? { cause: "This browser is blocking the connection. Allow Local network access for this site in the browser's settings." }
        : state?.phase === "failed" && state.fatal === true ? { cause: `This browser can't connect. ${fatalConnectionRecovery(state.reason)}` } : {}),
      lastSeen: updated ? `Last seen ${relativeTimestamp(Date.parse(updated))} · ${clockLabel(Date.parse(updated))}` : 'Not yet seen in this visit',
      runtime: machineInfo.get(machine.id)?.version,
      installed: machineInstalledVersion(machine.id),
      latestRelease: latestRelease.version,
      fleet: { operate: fleetControlGate(machine.scopes, "add-workers", location.origin), manage: fleetControlGate(machine.scopes, "stop-worker", location.origin) } };
  }));
}

async function allowManagingWorkers(machineId: string): Promise<void> {
  const error = document.querySelector<HTMLElement>("#paired-machines-error");
  try {
    await launchConnection(machineId).enableFactoryOperate();
    if (error) { error.hidden = true; error.textContent = ""; }
  } catch (failure) {
    if (error) { error.textContent = failure instanceof Error ? failure.message : "Could not allow managing workers."; error.hidden = false; }
  }
  renderMachineRegister();
}

function renderMachineRegister(): void {
  const footer = selectedSession && phoneLayout() ? null : document.querySelector<HTMLElement>('#hub-footer-badges');
  const dialog = document.querySelector<HTMLDialogElement>('#paired-machines-dialog[open]');
  if (!footer && !dialog) return;
  const rows = pairedMachineRows();
  if (footer) {
    const counted = machines.size === 0 || [...machines.keys()].some((id) => fleetCatalogUpdatedAt.has(id));
    const counts = [...machines.keys()].map((id) => visibleSessions(id).filter(session => supervisorTarget(session)));
    const total = counts.reduce((sum, listed) => sum + listed.length, 0);
    const stale = counts.reduce((sum, listed) => sum + listed.filter((session) => session.stale).length, 0);
    const lastKnown = (!counted && cachedCatalogs.size > 0) || stale;
    const markup = machineFooterMarkup(rows, counted || lastKnown ? total : undefined, `${__HUB_VERSION__} · ${__HUB_BUILD__}`, !machineCatalogLoaded, lastKnown);
    const button = footer.querySelector<HTMLButtonElement>('#paired-machines-toggle');
    if (!button) footer.innerHTML = markup;
    else {
      const template = document.createElement('template'); template.innerHTML = markup;
      const nextButton = template.content.querySelector('button')!;
      if (button.innerHTML !== nextButton.innerHTML) button.replaceChildren(...nextButton.childNodes);
      const meta = footer.querySelector('.hub-footer-meta')!;
      const nextMeta = template.content.querySelector('.hub-footer-meta')!;
      if (meta.innerHTML !== nextMeta.innerHTML) meta.replaceChildren(...nextMeta.childNodes);
    }
  }
  const footerToggle = document.getElementById('paired-machines-toggle');
  if (footerToggle) footerToggle.onclick = () => openMachineRegister(footerToggle);
  if (dialog) drawMachineRegister(dialog, rows, false);
}

function drawMachineRegister(dialog: HTMLDialogElement, rows: PairedMachineRow[], reorder: boolean): void {
  const list = dialog.querySelector<HTMLElement>('#paired-machines-list')!;
  let filters = dialog.querySelector<HTMLElement>("#paired-machine-filters");
  if (!filters) { filters = document.createElement("div"); filters.id = "paired-machine-filters"; filters.className = "conversation-filters"; list.before(filters); }
  conversationList.renderMachineFilters(filters, rows.map((row) => ({ id: row.id, label: row.label, online: row.connected })), () => { dismissModal(dialog); });
  renderPairedMachines(list, rows, forgetPairedMachine, {
    reorder,
    copy: (text) => navigator.clipboard.writeText(text),
    allowManagingWorkers: allowManagingWorkers,
    restartHub,
    installations: (id) => {
      const machine = machines.get(id);
      const connection = connections.get(id);
      if (machine && connection) void import("./installation-inventory").then(({ openInstallationInventory }) => openInstallationInventory(document, machine, connection, async () => {
        await installationAccess.forgetRevoked(machine.id, machine.baseUrl, machine.deviceId);
        await forgetPairedMachine(id);
        window.setTimeout(() => {
          toast(`This browser's access to ${machine.label} was revoked.`);
          const visible = (node: HTMLElement | null): node is HTMLElement => node !== null && node.getClientRects().length > 0;
          const open = document.querySelector<HTMLDialogElement>("dialog[open]");
          const next = open
            ? [open.querySelector<HTMLElement>("#paired-machines-add")].find(visible)
            : [document.getElementById("empty-pair"), document.getElementById("pair-toggle"), document.getElementById("paired-machines-toggle")].find(visible);
          next?.focus();
        }, 0);
      })).catch(() => toast("Could not open installations. Try again or reload Commander.", { failure: true }));
    },
  });
  document.getElementById('paired-machines-close')!.onclick = () => { dismissModal(dialog); };
  document.getElementById('paired-machines-add')!.onclick = () => { closeModal(dialog, { restoreFocus: false }); openPairDialog(); };
}

function openMachineRegister(opener?: Element): void {
  const dialog = pairedMachinesDialog();
  drawMachineRegister(dialog, pairedMachineRows(), true);
  commandPaletteOpen = false;
  const palette = document.querySelector<HTMLDialogElement>('#command-palette');
  if (palette) closeModal(palette, { restoreFocus: false });
  openModal(dialog, { opener, fallbackOpener: '#paired-machines-toggle' });
  dialog.querySelector<HTMLElement>('#paired-machines-list')!.scrollTop = 0;
  dialog.scrollTop = 0;
}

function pairedMachinesDialog(): HTMLDialogElement {
  const existing = document.querySelector<HTMLDialogElement>('#paired-machines-dialog');
  if (existing) return existing;
  const template = document.createElement('template');
  setHtml(template, trustedHtml(pairedMachinesDialogMarkup()));
  const dialog = template.content.firstElementChild as HTMLDialogElement;
  document.body.append(dialog);
  return dialog;
}

async function forgetPairedMachine(id: string): Promise<void> {
  const error = document.getElementById('paired-machines-error');
  if (error) error.hidden = true;
  try {
    const machine = machines.get(id);
    if (machine) {
      conversationPersistenceBlocked.add(id);
      const fence = credentialFence(machine);
      await sendJournal.purge(id, fence, notificationHeads(id));
      readmittedCredentials.delete(JSON.stringify([id, fence.credentialId, fence.generation]));
    }
    await catalog.remove(id);
  }
  catch { conversationPersistenceBlocked.delete(id); if (error) { error.hidden = false; error.textContent = 'Could not remove this pairing. Try again.'; } else toast('Could not remove this pairing. Try again.', { failure: true }); return; }
  connections.get(id)?.stop(); firstConnections.forget(id);
  connections.delete(id); machines.delete(id); sessions.delete(id); workerHosts.delete(id); cachedCatalogs.delete(id); themes.forget(id);
  if (previewedSession?.machineId === id) previewedSession = undefined;
  if (launchDroppedMachines.delete(id)) saveLaunchDropped(launchDroppedStorage, launchDroppedMachines);
  purgeMachineConversations(id, { forgetInMemory: true });
  window.clearTimeout(catalogExpiryTimers.get(id)); catalogExpiryTimers.delete(id); catalogExpiresAt.delete(id);
  selection = forgetMachine(selection, id);
  if (restoreTarget?.machineId === id) restoreTarget = undefined;
  if (openAfterPairing === id) openAfterPairing = undefined;
  if (selectedMachineId === id) {
    clearStoredSelection(selectionStorage());
    const next = machines.keys().next().value;
    if (next) commitSelection({ machineId: next }); else applySelection(undefined);
  }
  const dialog = document.querySelector<HTMLDialogElement>('#paired-machines-dialog');
  if (dialog?.open) { renderMachineRegister(); document.getElementById('paired-machines-close')?.focus(); }
  render();
}

function hydrateInboxThreads(events: Parameters<typeof inboxThreads>[0]): void {
  let changed = false;
  for (const machine of machines.values()) {
    for (const turns of inboxThreads(events, machine.id).values()) {
      const { session, databaseId } = turns[0];
      const binding = sessions.get(machine.id)?.find(item => item.name === session);
      if (!binding || (databaseId ?? session) !== (binding.database_id ?? session)) continue;
      const history = conversationHistory(sessionKey(machine.id, session), session);
      for (const turn of turns) {
        if (turn.kind !== "command" && !admitNotification(machine, databaseId ?? session, turn.notificationId)) continue;
        if (turn.kind === "reply") {
          history.hydrateReply({
            notification_id: turn.notificationId,
            reply_to: turn.replyTo,
            answered_ids: turn.answeredIds,
            message: turn.message,
            summary: turn.summary,
            device_id: turn.deviceId,
            ...(turn.turnKind ? { kind: turn.turnKind as OperatorReply["kind"] } : {}),
            attachments: turn.attachments as OperatorReply["attachments"],
            session,
            at: turn.at,
          });
          changed = true;
        } else if (turn.kind === "message") {
          history.hydrateSend({
            notification_id: turn.notificationId,
            target: "supervisor",
            text: turn.text,
            state: "acknowledged",
            stamped: true,
            device_id: turn.deviceId,
            ...(turn.operatorLabel ? { operator_label: turn.operatorLabel } : {}),
            session,
            at: turn.at,
          });
          changed = true;
        }
      }
    }
  }
  if (changed) { updateConversationViews(); renderConversationList(); }
}

const installationEnrollmentTried = new Set<string>();
function enrollPairedInstallations(operatorInbox: OperatorInboxController): void {
  for (const machine of machines.values()) {
    const connection = connections.get(machine.id);
    if (!connection || installationEnrollmentTried.has(machine.id) || connection.snapshot().phase !== "live") continue;
    if (machine.accountEnrollment?.state === "enrolled") continue;
    installationEnrollmentTried.add(machine.id);
    void import("./inbox/hub-enrollment").then(({ enrollPairedInstallation }) => enrollPairedInstallation(connection, operatorInbox.client, machine.publicKey))
      .then((outcome) => {
        if (outcome.kind === "enrolled") {
          machine.accountEnrollment = outcome.enrollment;
          void catalog.put(machine).catch(() => undefined);
        }
      })
      .catch(() => {  });
  }
}

const inboxStore = new IndexedDbInboxStore(window.indexedDB);
let operatorInbox: Promise<OperatorInboxController> | undefined;
let inboxView: InboxView | undefined;

function loadOperatorInbox(): Promise<OperatorInboxController> {
  return operatorInbox ??= import("./inbox/controller").then(async ({ OperatorInboxController, startInboxLoop }) => {
    const inbox = new OperatorInboxController({
      origin: document.querySelector<HTMLMetaElement>('meta[name="cas-operator-inbox-origin"]')?.content ?? relayOrigin ?? "",
      store: inboxStore,
      pageOrigin: window.location.origin,
      locks: navigator.locks ?? null,
      channel: typeof BroadcastChannel === "function" ? new BroadcastChannel("cas-operator-inbox") : null,
    });
    let loop: AbortController | undefined;
    inbox.subscribe(snapshot => {
      if (snapshot.state.kind === "ready") {
        if (!loop) {
          loop = new AbortController();
          startInboxLoop(inbox, loop.signal);
        }
        enrollPairedInstallations(inbox);
      } else {
        loop?.abort();
        loop = undefined;
      }
      hydrateInboxThreads(snapshot.events);
    });
    await inbox.load().catch(() => {  });
    return inbox;
  }).catch(error => {
    operatorInbox = undefined;
    throw error;
  });
}

async function restoreOperatorInbox(): Promise<void> {
  try {
    if (operatorInbox) {
      const inbox = await operatorInbox;
      hydrateInboxThreads((await inbox.snapshot()).events);
    } else if (await inboxStore.loadIdentity() || await inboxStore.loadPending()) {
      await loadOperatorInbox();
    }
  } catch {  }
}

async function openOperatorInbox(): Promise<void> {
  try {
    const [inbox, { InboxView }] = await Promise.all([loadOperatorInbox(), import("./inbox/inbox-view")]);
    inboxView ??= new InboxView(inbox, { defaultLabel: browserLabel(navigator.userAgent) });
    await inboxView.open();
  } catch {
    toast("Could not open the Inbox. Try again or reload Commander.", { failure: true });
  }
}
