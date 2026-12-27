// A link the app does not know (`octet://nowhere`, an 8 KB path, odd characters) lands on the
// Inbox when paired and on Pair when not (or while Pair's notifications step is up), never on the
// router's own "Unmatched Route" page.
import AsyncStorage from "@react-native-async-storage/async-storage";
import { act, fireEvent, screen, waitFor } from "@testing-library/react-native";
import { router } from "expo-router";

import { redirectSystemPath } from "../../app/+native-intent";
import { pairLinkTo } from "../testing/fakes";
import { RELAY, hear, launch, mount, pairedStorage } from "../testing/screenRig";
import { flush } from "../testing/ui";

// The app's config as built, with the EAS project id a test gives (none unless it does).
let mockProject: string | undefined;
jest.mock("expo-constants", () => {
  const actual = jest.requireActual<{ default: { expoConfig?: { extra?: object } } & Record<string | symbol, unknown> }>("expo-constants").default;
  const expoConfig = () =>
    mockProject === undefined ? actual.expoConfig : { ...actual.expoConfig, extra: { ...actual.expoConfig?.extra, eas: { projectId: mockProject } } };
  return { __esModule: true, default: new Proxy({}, { get: (_target, prop) => (prop === "expoConfig" ? expoConfig() : actual[prop]) }) };
});
afterEach(() => {
  mockProject = undefined;
});

const ODD = "/%00%ff/<script>/\u202e/ü/😀";
const LONG = `/${"x".repeat(8_192)}`;

describe("a link the app does not know", () => {
  it.each(["/nowhere", "/nowhere/deeper?a=1", ODD, LONG])("opens the Inbox on a paired phone: %#", async (path) => {
    await pairedStorage();
    await launch(path, {}, []);
    await flush();
    expect(screen.queryByText(/Unmatched Route/)).toBeNull();
    expect(screen.getByTestId("inbox-list")).toBeTruthy();
  });

  it("opens Pair on a phone with no Mac", async () => {
    await AsyncStorage.clear();
    await mount("/nowhere", {});
    await flush();
    expect(screen.queryByText(/Unmatched Route/)).toBeNull();
    expect(screen.getByTestId("scan-frame")).toBeTruthy();
  });

  it("from inside the app too, and back does not return to it", async () => {
    await pairedStorage();
    const rig = await launch("/settings", {}, []);
    await act(async () => router.push("/nowhere" as never));
    await flush();
    expect(screen.queryByText(/Unmatched Route/)).toBeNull();
    expect(screen.getByTestId("inbox-list")).toBeTruthy();
    await act(async () => router.back());
    await flush();
    expect(rig.view.getPathname()).toBe("/settings");
  });

  it("opens Pair on a paired phone while the notifications step is up", async () => {
    // A build with an EAS project id offers notifications after a pairing: here, the Mac's again.
    mockProject = "11111111-2222-3333-4444-555555555555";
    await pairedStorage();
    const rig = await launch("/", {}, []);
    await act(async () => router.push("/pair?add=1"));
    await fireEvent.changeText(screen.getByLabelText("Pairing link"), pairLinkTo("mac", "ab".repeat(32), { relay: RELAY }));
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    const pairing = rig.sockets.last;
    await act(async () => {
      pairing.open();
      const [command] = pairing.commandsOf("pair");
      pairing.receive({ type: "paired", req: command?.req, device: "iPhone", name: "mac" });
      pairing.drop(1000);
    });
    await screen.findByRole("button", { name: "Not now" });
    await waitFor(() => expect(rig.sockets.last).not.toBe(pairing));
    await hear(rig, []);
    expect(rig.hub.snapshot()).toMatchObject({ status: "paired", offer: true });
    await act(async () => router.push("/nowhere" as never));
    await flush();
    expect(screen.queryByText(/Unmatched Route/)).toBeNull();
    expect(rig.view.getPathname()).toBe("/pair");
    expect(screen.getByRole("button", { name: "Not now" })).toBeTruthy();
  });

  it("is turned into the Inbox by the link rewrite, before the router parses it", () => {
    expect(redirectSystemPath({ path: "octet://nowhere", initial: true })).toBe("/");
  });
});
