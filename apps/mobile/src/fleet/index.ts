// The app's links to its Macs: up to `MAX_MACS` pairings, each a `MacLink` (its client, its private
// key in the keychain, its push registration and its notice), and the `Fleet` that owns them:
// where the pairings come from, how pairing and unpairing keep them, and what the app's lifecycle
// does to every link. No JSX here: screens read the app's Fleet through `FleetContext` (hooks.ts),
// whose default it is; only tests provide another.
//
// The parts are the files beside this one: the keychain (`keychain.ts`), one link (`macLink.ts`),
// push registration (`push.ts`), background sends (`handOver.ts`), the approve link's session
// (`resolve.ts`), the pairing in flight (`pairingAttempt.ts`), the Fleet (`fleet.ts`) and the hooks
// (`hooks.ts`). Importers take them from here, as `src/fleet`.
export { TOKEN_KEY, tokenKey, tokenKeyOf, type Keychain, type KeyStore } from "./keychain";
export { MacLink, type MacInfo } from "./macLink";
export type { PushResult } from "./push";
export {
  APPROVE_WAIT_MS,
  Fleet,
  HAND_OVER_MS,
  NOT_A_LINK,
  NOT_FROM_THAT_MAC,
  UNPAIR_FAILED_NOTICE,
  unpairedNotice,
  type FleetOptions,
  type FleetSnapshot,
  type HubStatus,
  type PairResult,
} from "./fleet";
export {
  FleetContext,
  fleet,
  useClient,
  useFleetRefresh,
  useFleetStatus,
  useFleet,
  useIsPaired,
  useLinks,
  useMac,
  useMacLabel,
  useMacNames,
  useMacs,
  useNotice,
  useNotices,
  useOffer,
} from "./hooks";
