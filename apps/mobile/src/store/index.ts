// The app's state: the sessions each paired Mac's hub lists and, for each, what the phone knows of
// it. Every session is keyed `"<mac>/<session>"` (src/macs.ts): the hub's raw id is only on the
// wire. A zustand store without React in it; its hooks select parts of it so a screen re-renders
// only for what it shows. The batches of every Mac's client go through one coalescer
// (src/coalesce.ts) and are applied in one `set`, and every part that a batch did not change keeps
// its identity.
//
// The parts are the files beside this one: the rows (`rows.ts`), the store (`core.ts`), what a
// commit of batches does to it (`batches.ts`), the feed from each client (`feed.ts`), the streamed
// views (`views.ts`) and the hooks (`hooks.ts`). Importers take them from here, as `src/store`.
export type { ListedSession } from "./rows";
export { MAX_SENT, createOctetStore, hasEnded, type OctetState, type OctetStore } from "./core";
export { ENDED_KEPT_MS, connectStore, type ConnectOptions } from "./feed";
export { MAX_VIEWS, releaseSession, unwatch, watch } from "./views";
export {
  bindHooks,
  entriesNow,
  octetStore,
  useApprovals,
  useCatalog,
  useCatalogs,
  useStartModels,
  useConnecting,
  useDraft,
  useFirst,
  useEntries,
  useJournals,
  useLinkState,
  useListed,
  useListedMacs,
  useReadyMacs,
  useReplying,
  useSent,
  useSessionHead,
  useSessionInfo,
  useSessionState,
  useSessionStatus,
  useSessionTurn,
  useSessionUsage,
  useSessions,
  useTaskOpen,
  useTried,
  useTurns,
  useUsageRows,
  type SessionStatus,
} from "./hooks";
