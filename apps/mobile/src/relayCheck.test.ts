// What the Pair screen says of the relay a pairing link names, before the tap that pairs, and how a
// Mac is named while two paired Macs share a name.
import { DEFAULT_RELAY_HOST, isLocalHost, relayWarnings } from "./relayCheck";
import { macLabel, macLabels } from "./macs";

describe("the relay a pairing link names", () => {
  it("is not flagged when a paired Mac uses it already", () => {
    expect(relayWarnings("relay.example.com", ["relay.example.com"])).toEqual([]);
    expect(relayWarnings("relay.example.com:8443", ["other.example.org", "relay.example.com:8443"])).toEqual([]);
  });

  it("is flagged when no paired Mac uses it (another port is another relay)", () => {
    expect(relayWarnings("relay.evil.example.net", ["relay.example.com"])).toEqual(["relay.evil.example.net is not a relay your paired Macs use."]);
    expect(relayWarnings("relay.example.com:444", ["relay.example.com"])).toEqual(["relay.example.com:444 is not a relay your paired Macs use."]);
  });

  it("with no Mac paired, is flagged unless it is Octet's default relay", () => {
    expect(relayWarnings(DEFAULT_RELAY_HOST, [])).toEqual([]);
    expect(relayWarnings("relay.example.com", [])).toEqual(["relay.example.com is not Octet's default relay."]);
  });

  it.each(["10.0.0.7:8443", "127.0.0.1", "192.168.1.20:22", "8.8.8.8", "127.1", "0x7f.1", "1.2.3.0x10", "2130706433"])(
    "flags %s as an IP address",
    (relay) => {
      const host = relay.split(":")[0];
      expect(relayWarnings(relay, [relay])).toEqual([`${host} is an IP address, not a relay's name.`]);
    },
  );

  it.each(["localhost", "localhost:8443", "dev.localhost", "studio.local", "box.lan", "nas.home", "nas.home.arpa", "svc.internal", "intranet", "box.corp", "x.private"])(
    "flags %s as a private or local name",
    (relay) => {
      const host = relay.split(":")[0];
      expect(relayWarnings(relay, [relay])).toEqual([`${host} is a private or local name.`]);
    },
  );

  it.each(["relay.example.com", "1password.com", "a-1.example.io:8443", "local.example.com", "lan.example.org"])("does not flag %s by its shape", (relay) => {
    expect(relayWarnings(relay, [relay])).toEqual([]);
  });

  it("says every reason that applies, in order", () => {
    expect(relayWarnings("10.0.0.7:8443", ["relay.example.com"])).toEqual([
      "10.0.0.7:8443 is not a relay your paired Macs use.",
      "10.0.0.7 is an IP address, not a relay's name.",
    ]);
  });
});

describe("a Mac's name while another paired Mac has the same one", () => {
  const desk = { id: "m1", macName: "Desk", relay: "relay.example.com" };
  const copy = { id: "m2", macName: "desk", relay: "10.0.0.7:8443" };
  const studio = { id: "m3", macName: "Studio", relay: "relay.example.com" };

  it("carries its relay, for each of the two; a name no other Mac has is as it is", () => {
    expect(macLabel(desk, [desk, studio])).toBe("Desk");
    expect(macLabel(desk, [desk, copy, studio])).toBe("Desk (relay.example.com)");
    expect(macLabel(copy, [desk, copy, studio])).toBe("desk (10.0.0.7:8443)");
    expect(macLabel(studio, [desk, copy, studio])).toBe("Studio");
    expect([...macLabels([desk, copy, studio])]).toEqual([
      ["m1", "Desk (relay.example.com)"],
      ["m2", "desk (10.0.0.7:8443)"],
      ["m3", "Studio"],
    ]);
  });
});

describe("the reserved and router-made endings", () => {
  it.each(["relay.localdomain", "box.test", "relay.example", "example", "localdomain"])("%s is a private or local name", (host) => {
    expect(isLocalHost(host)).toBe(true);
  });

  it("the placeholder default relay's .invalid ending is not flagged as local", () => {
    expect(isLocalHost(DEFAULT_RELAY_HOST)).toBe(false);
    expect(isLocalHost("relay.invalid")).toBe(false);
  });

  it("a name that only contains such a word is not flagged", () => {
    expect(isLocalHost("test.relay.example.com")).toBe(false);
    expect(isLocalHost("mytest.io")).toBe(false);
  });
});
