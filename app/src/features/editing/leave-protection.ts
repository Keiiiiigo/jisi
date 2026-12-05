export type LeaveReason = "navigate" | "switch-object" | "close" | "exit";
export type LeaveContentRevision = number | string;

export interface LeaveProtection {
  id: string;
  instanceToken?: object;
  shouldProtect: () => boolean;
  revision?: () => LeaveContentRevision;
  request: (continueLeave: () => void, reason: LeaveReason) => void;
}

type RegisteredProtection = { instance: number; protection: LeaveProtection };
type Participant = {
  instance: number;
  contentRevision: LeaveContentRevision | undefined;
  approved: boolean;
  protectedAtApproval: boolean | null;
};
type ActiveLeave = {
  requestRevision: number;
  reason: LeaveReason;
  participants: Map<string, Participant>;
  continueLeave: () => void;
};

const protections = new Map<string, RegisteredProtection>();
let nextRequestRevision = 0;
let nextInstance = 0;
let activeLeave: ActiveLeave | null = null;

const sameRevision = (left: LeaveContentRevision | undefined, right: LeaveContentRevision | undefined) =>
  left === right;

function requestParticipant(request: ActiveLeave, entry: RegisteredProtection) {
  if (activeLeave !== request || !entry.protection.shouldProtect()) return;
  const participant: Participant = {
    instance: entry.instance,
    contentRevision: entry.protection.revision?.(),
    approved: false,
    protectedAtApproval: null,
  };
  request.participants.set(entry.protection.id, participant);
  entry.protection.request(
    () =>
      approveProtectedLeave(entry.protection.id, request.requestRevision, entry.instance, participant.contentRevision),
    request.reason,
  );
}

function reconcileProtectedLeave(request: ActiveLeave) {
  if (activeLeave !== request) return;
  for (const [id, participant] of Array.from(request.participants)) {
    const current = protections.get(id);
    if (!current) {
      request.participants.delete(id);
      continue;
    }
    if (current.instance !== participant.instance) {
      if (current.protection.shouldProtect()) requestParticipant(request, current);
      else request.participants.delete(id);
      continue;
    }
    if (!participant.approved) continue;
    const currentRevision = current.protection.revision?.();
    const revisionChanged = current.protection.revision
      ? !sameRevision(currentRevision, participant.contentRevision)
      : participant.protectedAtApproval === false && current.protection.shouldProtect();
    if (revisionChanged) requestParticipant(request, current);
  }
  for (const entry of protections.values()) {
    if (!request.participants.has(entry.protection.id) && entry.protection.shouldProtect())
      requestParticipant(request, entry);
  }
  if (activeLeave !== request || Array.from(request.participants.values()).some((participant) => !participant.approved))
    return;
  activeLeave = null;
  request.continueLeave();
}

function approveProtectedLeave(
  id: string,
  requestRevision: number,
  instance: number,
  contentRevision: LeaveContentRevision | undefined,
) {
  const request = activeLeave;
  if (!request || request.requestRevision !== requestRevision) return;
  const participant = request.participants.get(id);
  const current = protections.get(id);
  if (
    !participant ||
    participant.approved ||
    participant.instance !== instance ||
    !sameRevision(participant.contentRevision, contentRevision) ||
    current?.instance !== instance
  )
    return;
  if (current.protection.revision && !sameRevision(current.protection.revision(), contentRevision)) {
    if (current.protection.shouldProtect()) requestParticipant(request, current);
    else {
      request.participants.delete(id);
      reconcileProtectedLeave(request);
    }
    return;
  }
  participant.approved = true;
  participant.protectedAtApproval = current.protection.shouldProtect();
  reconcileProtectedLeave(request);
}

export function registerLeaveProtection(protection: LeaveProtection) {
  const entry = { instance: ++nextInstance, protection };
  protections.set(protection.id, entry);
  const request = activeLeave;
  if (request && protection.shouldProtect()) requestParticipant(request, entry);
  return () => {
    if (protections.get(protection.id) !== entry) return;
    protections.delete(protection.id);
    if (activeLeave?.participants.get(protection.id)?.instance === entry.instance) activeLeave = null;
  };
}

/** Synchronously invalidates an approval when an owner changes before React can re-render. */
export function notifyLeaveProtectionChanged(id: string, instanceToken: object) {
  const request = activeLeave;
  const entry = protections.get(id);
  if (!entry || entry.protection.instanceToken !== instanceToken) return;
  window.dispatchEvent(new CustomEvent("jisi:leave-protection-content-changed", { detail: { id } }));
  if (!request) return;
  const participant = request.participants.get(id);
  const revision = entry.protection.revision?.();
  if (!entry.protection.shouldProtect()) {
    if (
      participant &&
      participant.instance === entry.instance &&
      !sameRevision(participant.contentRevision, revision)
    ) {
      request.participants.delete(id);
      reconcileProtectedLeave(request);
    }
    return;
  }
  if (!participant || participant.instance !== entry.instance || !sameRevision(participant.contentRevision, revision))
    requestParticipant(request, entry);
}

/** Cancels only the in-WebView barrier when native coordination invalidates it. */
export function invalidateProtectedLeave() {
  activeLeave = null;
}

/** Returns true when leaving was intercepted and must be resumed by every dirty editor. */
export function requestProtectedLeave(continueLeave: () => void, reason: LeaveReason) {
  if (activeLeave) return true;
  const participants = Array.from(protections.values()).filter((entry) => entry.protection.shouldProtect());
  if (participants.length === 0) {
    continueLeave();
    return false;
  }
  const request: ActiveLeave = {
    requestRevision: ++nextRequestRevision,
    reason,
    participants: new Map(),
    continueLeave,
  };
  activeLeave = request;
  for (const participant of participants) requestParticipant(request, participant);
  return true;
}

export function hasProtectedLeave() {
  return Array.from(protections.values()).some((entry) => entry.protection.shouldProtect());
}

export function cancelProtectedLeave(reason: LeaveReason) {
  activeLeave = null;
  if (reason === "close" || reason === "exit")
    window.dispatchEvent(new Event("jisi:native-exit-draft-flush-cancelled"));
}
