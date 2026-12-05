export interface IdeaEditDraft {
  version: 1;
  ideaId: string;
  baseVersion: number;
  title: string;
  notes: string;
  tags: string;
  pendingOperationId: string | null;
  pendingPayload: { title: string; notes: string; tags: string[] } | null;
  pendingPayloadHash: string | null;
  state: "editing" | "saving" | "result_unknown" | "explicit_failed";
  updatedAt: string;
}

const editKey = (ideaId: string) => `jisi.idea.edit.v1.${ideaId}`;

function parse<T>(raw: string | null): T | null {
  try {
    return raw ? (JSON.parse(raw) as T) : null;
  } catch {
    return null;
  }
}

export function readIdeaEditDraft(ideaId: string): IdeaEditDraft | null {
  const value = parse<IdeaEditDraft>(localStorage.getItem(editKey(ideaId)));
  return value?.version === 1 && value.ideaId === ideaId ? value : null;
}

export function writeIdeaEditDraft(value: Omit<IdeaEditDraft, "version" | "updatedAt">): IdeaEditDraft {
  const next: IdeaEditDraft = { version: 1, ...value, updatedAt: new Date().toISOString() };
  localStorage.setItem(editKey(value.ideaId), JSON.stringify(next));
  return next;
}

export function clearIdeaEditDraft(ideaId: string): void {
  localStorage.removeItem(editKey(ideaId));
}
