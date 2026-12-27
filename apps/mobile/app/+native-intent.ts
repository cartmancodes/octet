// Links the system opens into the app, before the router reads them.
//
// An approve link from the Island's Allow (`octet://approve/...`) is `useIncoming`'s alone
// (src/incoming.ts, which the shell calls): it opens the Inbox, and the approval's session over it
// only for a known Mac, a live session and a waiting approval. The router is given nothing for it
// (null: it stays where it is, or starts on the Inbox), so no navigation of its own lands after the
// shell's. The link itself never allows anything.
//
// A well-formed pairing link (`octet://pair/...`, from the phone's camera, a tap, or a paste into
// the browser) opens Pair with the link filled in, in its add mode (a phone with no Mac shows the
// first pairing's screen anyway). The link only fills the field: pairing waits for the user's tap,
// and then for the owner's answer at the Mac.
//
// Anything else (the app's own root, a pairing link that is not one, a path, another scheme) becomes
// the Inbox (`/`; Pair with no Mac, app/+not-found.tsx), and the router never parses it: its query
// parser (`query-string` through `decode-uri-component`) takes quadratic time, and worse, on runs
// of malformed percent-encoding, so a crafted link could hang the app. What it is given is `/`, or
// Pair with a link of base64url characters percent-encoded whole.
import { isDevBuild } from "../src/build";
import { parsePairLink } from "../src/client/link";
import { handOverApproveLink, isApproveUrl, isPairUrl } from "../src/navigation";

/** The app's home route: the Inbox (Pair with no Mac). */
const HOME = "/";

export function redirectSystemPath({ path }: { path: string; initial: boolean }): string | null {
  if (isApproveUrl(path)) {
    handOverApproveLink(path);
    return null;
  }
  if (isPairUrl(path) && parsePairLink(path, isDevBuild()) !== null) return `/pair?add=1&link=${encodeURIComponent(path.trim())}`;
  return HOME;
}
