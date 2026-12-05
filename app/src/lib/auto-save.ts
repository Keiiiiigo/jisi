/** Edits are saved this long after typing stops. Off under vitest so tests drive saves explicitly. */
export const DEFAULT_AUTO_SAVE_DELAY_MS: number | null = import.meta.env.MODE === "test" ? null : 800;
