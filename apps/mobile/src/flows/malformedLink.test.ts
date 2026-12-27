// A link the system opens is checked before the router reads it (app/+native-intent.ts): the
// router's query parser (`query-string`, through `decode-uri-component`) takes time that grows
// quadratically, and worse, with runs of malformed percent-encoding (GHSA-qr28-fpjm-wq7f,
// GHSA-vcc3-ghjq-m6fr), so a crafted `octet://` link could hang the app. Only a well-formed pairing
// link reaches the router, as Pair with the link percent-encoded whole; an approve link is the
// shell's (the router is given nothing); anything else becomes the Inbox, `/`.
import queryString from "query-string";

import { redirectSystemPath } from "../../app/+native-intent";
import { parseApproveLink, watchApproveLinks } from "../navigation";
import { pairLinkTo } from "../testing/fakes";

/** The advisory's pattern: a run of percent-escapes that are not UTF-8, which the decoder tries
 * again and again in pieces. */
const RUN = "%ea%ba%5a%ba".repeat(20_000);

const route = (path: string): { to: string | null; ms: number } => {
  const t = performance.now();
  const to = redirectSystemPath({ path, initial: true });
  return { to, ms: performance.now() - t };
};

/** What the router's parser makes of the query of `to`, timed. */
function parsed(to: string): number {
  const t = performance.now();
  const at = to.indexOf("?");
  if (at >= 0) queryString.parse(to.slice(at + 1));
  return performance.now() - t;
}

describe("a malformed link the system opens", () => {
  it.each([
    ["the advisory's run in a query", `octet://nowhere?a=${RUN}`],
    ["the advisory's run in a path", `octet://nowhere/${RUN}`],
    ["the advisory's run as a pairing link's payload", `octet://pair/${RUN}`],
    ["the advisory's run after a good pairing link", `${pairLinkTo("mac", "ab".repeat(32))}?x=${RUN}`],
    ["a cut escape", "octet://pair/%E0%A4%A"],
    ["a lone percent", "octet://%"],
    ["a session path with a cut escape", "octet:///session/%E0%A4%A"],
    ["a pairing link that is not one", "octet://pair/AAAA"],
    ["a route path", "/session/x"],
    ["a route path with a query", "/settings?x=%ea%ba"],
    ["another scheme", "https://evil.example/pair?x=%ea"],
    ["a development launcher link", "exp+octet://expo-development-client/?url=http%3A%2F%2F10.0.0.7%3A8081"],
    ["a huge one", `octet://${"x".repeat(1_000_000)}`],
  ])("%s: becomes the Inbox at once", (_name, path) => {
    const { to, ms } = route(path);
    expect(to).toBe("/");
    expect(ms).toBeLessThan(250);
  });

  it("an approve link, malformed too, goes to the shell, which checks it at once; the router is given nothing", () => {
    const url = `octet://approve/${RUN}/1-2/3`;
    const got: string[] = [];
    const stop = watchApproveLinks((u) => got.push(u));
    expect(route(url)).toMatchObject({ to: null });
    stop();
    expect(got).toEqual([url]);
    const t = performance.now();
    expect(parseApproveLink(url)).toBeNull();
    expect(performance.now() - t).toBeLessThan(250);
  });

  it("the app's own root becomes the Inbox", () => {
    for (const path of ["octet://", "octet:///", "/", ""]) expect(route(path).to).toBe("/");
  });

  it("a well-formed pairing link opens Pair, filled in, with a query the router parses at once", () => {
    const link = pairLinkTo("mac", "ab".repeat(32));
    const { to } = route(link);
    expect(to).toBe(`/pair?add=1&link=${encodeURIComponent(link)}`);
    expect(parsed(to ?? "")).toBeLessThan(50);
    expect(queryString.parse((to ?? "").split("?")[1] ?? "").link).toBe(link);
  });
});
