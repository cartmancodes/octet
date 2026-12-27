// Route: app/pair.tsx
// Pair: the camera panel, the code and name fields, pairing and what it says, the notifications
// step after pairing, and pairing another machine.
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react-native";
import AsyncStorage from "@react-native-async-storage/async-storage";
import * as SecureStore from "expo-secure-store";
import * as Notifications from "expo-notifications";
import { Alert, Platform, StyleSheet, type AlertButton } from "react-native";
import { SafeAreaProvider } from "react-native-safe-area-context";

import { redirectSystemPath } from "../../app/+native-intent";
import Pair from "../../app/pair";
import { FakeClock, Sockets, channelOf, hubKeyOf, pairLinkTo } from "../testing/fakes";
import { fromHex } from "../client/link";
import { newKeyPair } from "../client/noise";
import { DEV_BUILD_WARNING } from "../components/DevBuildBanner";
import { FleetContext, Fleet, TOKEN_KEY, tokenKeyOf } from "../fleet";
import { TOO_MANY_MACS } from "../macs";
import { loadSettings, saveSettings } from "../persist";
import { createOctetStore } from "../store";
import { dark, light } from "../theme";
import { hideToast, toastStore } from "../toast";
import { M, newM } from "../testing/keys";
import { TOKEN } from "../testing/builders";
import { LARGEST_TEXT, keyboardBehavior, setTextScale } from "../testing/ui";

const mockRouter = { replace: jest.fn(), push: jest.fn(), back: jest.fn(), canGoBack: jest.fn(() => true) };
let mockParams: Record<string, string> = {};
jest.mock("expo-router", () => ({ useRouter: () => mockRouter, useLocalSearchParams: () => mockParams }));

type Permission = { granted: boolean; canAskAgain: boolean; status: string } | null;
const mockCamera: { permission: Permission; request: jest.Mock; props: Record<string, unknown> | null } = {
  permission: null,
  request: jest.fn(),
  props: null,
};
jest.mock("expo-camera", () => {
  const { View } = jest.requireActual("react-native");
  return {
    CameraView: (props: Record<string, unknown>) => {
      mockCamera.props = props;
      return <View testID="camera" />;
    },
    useCameraPermissions: () => [mockCamera.permission, mockCamera.request],
  };
});

let mockProject: string | undefined;
jest.mock("expo-constants", () => ({
  __esModule: true,
  default: {
    get expoConfig() {
      return { extra: { eas: { projectId: mockProject } } };
    },
  },
}));

const METRICS = { frame: { x: 0, y: 0, width: 390, height: 844 }, insets: { top: 47, left: 0, right: 0, bottom: 34 } };
const SECRET = "ab".repeat(32);
const LINK = pairLinkTo("mac", SECRET, { relay: "relay.example.test" });
const GRANTED = { granted: true, canAskAgain: true, status: "granted" };
const DENIED = { granted: false, canAskAgain: false, status: "denied" };

async function open(permission: Permission = GRANTED) {
  mockCamera.permission = permission;
  const sockets = new Sockets();
  const clock = new FakeClock();
  const hub = new Fleet({
    factory: () => sockets.factory,
    newKey: () => newKeyPair(() => fromHex(TOKEN) ?? new Uint8Array(32)),
    store: createOctetStore(),
    clientOptions: { now: clock.now, schedule: clock.schedule },
    newId: newM,
  });
  await hub.init();
  await render(
    <SafeAreaProvider initialMetrics={METRICS}>
      <FleetContext.Provider value={hub}>
        <Pair />
      </FleetContext.Provider>
    </SafeAreaProvider>,
  );
  return { sockets, hub };
}

/** The Mac holds the pairing the app just sent for the owner's answer: it sends its code. */
async function holdIt({ sockets }: { sockets: Sockets }, code = "482913"): Promise<void> {
  const socket = sockets.last;
  await act(async () => {
    socket.open();
    const [command] = socket.commandsOf("pair");
    socket.receive({ type: "pair_code", req: command?.req, code });
  });
}

/** The Mac accepts the pairing the app just sent: its code, then `paired` under its name `mac`. */
async function accept({ sockets }: { sockets: Sockets }): Promise<void> {
  const socket = sockets.last;
  await act(async () => {
    socket.open();
    const [command] = socket.commandsOf("pair");
    socket.receive({ type: "pair_code", req: command?.req, code: "482913" });
    socket.receive({ type: "paired", req: command?.req, device: "iPhone", name: "mac" });
    socket.drop(1000);
  });
}

/** "Enter code instead": the paste and name fields (a scan or a missing camera shows them too). */
const enter = async () => {
  const button = screen.queryByRole("button", { name: "Enter code instead" });
  if (button) await fireEvent.press(button);
};
const paste = async (text: string) => {
  await enter();
  await fireEvent.changeText(screen.getByLabelText("Pairing link"), text);
};

const scan = async (data: string) => {
  const onScan = mockCamera.props?.onBarcodeScanned as ((result: { data: string }) => void) | undefined;
  await act(async () => onScan?.({ data }));
};

beforeEach(async () => {
  await AsyncStorage.clear();
  await SecureStore.deleteItemAsync(TOKEN_KEY);
  await SecureStore.deleteItemAsync(tokenKeyOf(M));
  jest.clearAllMocks();
  mockRouter.canGoBack.mockReturnValue(true);
  mockParams = {};
  hideToast();
  mockCamera.props = null;
  mockProject = undefined;
});

describe("the Pair screen", () => {
  it("is a panel with 'Scan the code from octet pair', with a hint,, the camera in four accent corner brackets, and a sheet", async () => {
    await open();
    expect(screen.getByText("Scan the code from octet pair")).toBeTruthy();
    expect(screen.getByText("On your Mac, run octet pair in a terminal.")).toBeTruthy();
    const style = (el: { props: { style?: unknown } }) => StyleSheet.flatten(el.props.style as never) as Record<string, unknown>;
    const frame = style(screen.getByTestId("scan-frame"));
    expect(frame.width).toBe(240);
    // At least square: with the camera off, a large text size grows it to hold its words.
    expect(frame.minHeight).toBe(240);
    expect(frame.height).toBeUndefined();
    expect(screen.getByTestId("camera")).toBeTruthy();
    const corners = screen.getAllByTestId(/^scan-corner-/);
    expect(corners).toHaveLength(4);
    for (const corner of corners) expect([dark.accent, light.accent]).toContain(style(corner).borderColor);
    expect(screen.getByText("PAIRED")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Enter code instead" })).toBeTruthy();
  });

  it("keeps the paste and name fields away until 'Enter code instead'", async () => {
    await open();
    expect(screen.queryByLabelText("Pairing link")).toBeNull();
    expect(screen.queryByLabelText("Device name")).toBeNull();
    expect(screen.queryByRole("button", { name: "Pair" })).toBeNull();
    await fireEvent.press(screen.getByRole("button", { name: "Enter code instead" }));
    expect(screen.getByLabelText("Pairing link")).toBeTruthy();
    expect(screen.getByLabelText("Device name")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Pair" })).toBeTruthy();
  });

  it("shows the fields at once with the camera off, and says how to go on", async () => {
    await open(DENIED);
    expect(screen.getByLabelText("Pairing link")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Enter code instead" })).toBeNull();
  });

  it("an invalid scan is said in the sheet even with the fields away", async () => {
    await open();
    await scan("WIFI:S:cafe;;");
    expect(screen.getByText("That isn't an Octet pairing link")).toBeTruthy();
  });

  it("lists no Mac under PAIRED before a first pairing", async () => {
    await open();
    expect(screen.getByText("No Mac yet")).toBeTruthy();
  });


  it("toasts 'Paired with <mac>' after a pairing, and not before", async () => {
    const rig = await open();
    await paste(LINK);
    expect(toastStore.getState().toast).toBeNull();
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    expect(toastStore.getState().toast?.text).toBe("Paired with mac");
  });

  it("pairing a Mac again toasts the name it kept, not the hub's", async () => {
    await SecureStore.setItemAsync(tokenKeyOf("m000000aa"), TOKEN);
    await saveSettings({
      pairings: [
        { id: "m000000aa", relay: "wss://relay.example.test/", channel: channelOf("mac"), hubKey: hubKeyOf("mac"), deviceName: "iPhone", macName: "Desk" },
      ],
    });
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    expect(toastStore.getState().toast?.text).toBe("Paired with Desk");
  });

  it("a link to a Mac paired already asks for no name: the one the Mac knows stays", async () => {
    await SecureStore.setItemAsync(tokenKeyOf("m000000aa"), TOKEN);
    await saveSettings({
      pairings: [
        { id: "m000000aa", relay: "wss://relay.example.test/", channel: channelOf("mac"), hubKey: hubKeyOf("mac"), deviceName: "iPhone", macName: "Desk" },
      ],
    });
    await open();
    await enter();
    expect(screen.getByLabelText("Device name")).toBeTruthy();
    await paste(LINK);
    expect(screen.queryByLabelText("Device name")).toBeNull();
    expect(screen.getByText("Desk keeps the name it knows this phone by.")).toBeTruthy();
  });

  it("a link to one of two Macs sharing a name names it by its label there too", async () => {
    await SecureStore.setItemAsync(tokenKeyOf("m000000aa"), TOKEN);
    await SecureStore.setItemAsync(tokenKeyOf("m000000bb"), TOKEN);
    await saveSettings({
      pairings: [
        { id: "m000000aa", relay: "wss://relay.example.test/", channel: channelOf("mac"), hubKey: hubKeyOf("mac"), deviceName: "iPhone", macName: "Desk" },
        { id: "m000000bb", relay: "wss://other.example.test/", channel: channelOf("other"), hubKey: hubKeyOf("other"), deviceName: "iPhone", macName: "Desk" },
      ],
    });
    await open();
    await enter();
    await paste(LINK);
    expect(screen.getByText("Desk (relay.example.test) keeps the name it knows this phone by.")).toBeTruthy();
  });

  it("toasts nothing when the pairing fails", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.drop();
    expect(await screen.findByText("Can't reach your Mac")).toBeTruthy();
    expect(toastStore.getState().toast).toBeNull();
  });

  it("warns in a development build, and says nothing in a release build", async () => {
    const g = globalThis as { __DEV__?: boolean };
    const dev = g.__DEV__;
    try {
      g.__DEV__ = true;
      await open();
      expect(screen.getByText(DEV_BUILD_WARNING)).toBeTruthy();
      g.__DEV__ = false;
      await open();
      expect(screen.queryByText(DEV_BUILD_WARNING)).toBeNull();
    } finally {
      g.__DEV__ = dev;
    }
  });

  it("scans only QR codes", async () => {
    await open();
    expect(screen.getByTestId("camera")).toBeTruthy();
    expect(mockCamera.props?.barcodeScannerSettings).toEqual({ barcodeTypes: ["qr"] });
  });

  it("a scanned link asks which Mac before it pairs, and pairs only after the tap", async () => {
    const rig = await open();
    await scan(LINK);
    expect(screen.getByText("Pair with a new Mac?")).toBeTruthy();
    expect(screen.getByLabelText("Pairing link").props.value).toBe(LINK);
    expect(rig.sockets.all).toHaveLength(0);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    expect(await SecureStore.getItemAsync(tokenKeyOf(M))).toBe(TOKEN);
    expect((await loadSettings()).pairings.map((p) => p.channel)).toEqual([channelOf("mac")]);
  });

  it("Cancel drops a scanned link without pairing", async () => {
    const rig = await open();
    await scan(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText("Pair with a new Mac?")).toBeNull();
    expect(screen.getByLabelText("Pairing link").props.value).toBe("");
    expect(rig.sockets.all).toHaveLength(0);
    // The camera still sees the same code: it does not ask again until it sees another.
    await scan(LINK);
    expect(screen.queryByText("Pair with a new Mac?")).toBeNull();
  });

  it("a pasted link asks, and Pair is off until there is a valid link", async () => {
    const rig = await open();
    await enter();
    expect(screen.getByRole("button", { name: "Pair" }).props.accessibilityState.disabled).toBe(true);
    await paste(LINK);
    expect(screen.getByText("Pair with a new Mac?")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Pair" }).props.accessibilityState.disabled).toBe(false);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    expect(await SecureStore.getItemAsync(tokenKeyOf(M))).toBe(TOKEN);
  });

  it("an invalid pasted link says so, keeps Pair off and opens nothing", async () => {
    const { sockets } = await open();
    await paste("https://example.com/");
    expect(screen.getByText("That isn't an Octet pairing link")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Pair" }).props.accessibilityState.disabled).toBe(true);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    expect(sockets.all).toHaveLength(0);
    expect(mockRouter.replace).not.toHaveBeenCalled();
  });

  it("a link of the Tailscale days is not a pairing link, and opens nothing", async () => {
    const { sockets } = await open();
    await scan(`https://mac.tail1234.ts.net/#pair=${SECRET}`);
    expect(screen.getByText("That isn't an Octet pairing link")).toBeTruthy();
    await paste(`https://100.64.0.7:8443/#pair=${SECRET}`);
    expect(screen.getByText("That isn't an Octet pairing link")).toBeTruthy();
    expect(screen.queryByText(/^Pair with .*\?$/)).toBeNull();
    expect(screen.getByRole("button", { name: "Pair" }).props.accessibilityState.disabled).toBe(true);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    expect(sockets.all).toHaveLength(0);
  });

  it("no_code_is_shown_until_pair_code_arrives, and then the hub's own code is", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await act(async () => rig.sockets.last.open());
    // Connected, and the pair command sent: still no code, since the Mac has not held the phone.
    expect(rig.sockets.last.commandsOf("pair")).toHaveLength(1);
    expect(screen.queryByText("Check this code on your Mac")).toBeNull();
    expect(screen.queryByText(/^[0-9]{3} [0-9]{3}$/)).toBeNull();
    await holdIt(rig, "048213");
    expect(screen.getByText("Check this code on your Mac")).toBeTruthy();
    expect(screen.getByText("048 213")).toBeTruthy();
    // The owner says yes at the Mac: the code goes with the pairing screen.
    const [command] = rig.sockets.last.commandsOf("pair");
    await act(async () => rig.sockets.last.receive({ type: "paired", req: command?.req, device: "iPhone", name: "mac" }));
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
  });

  it("the code goes when the Mac says no, and the hub's words show", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await holdIt(rig);
    expect(screen.getByText("482 913")).toBeTruthy();
    const [command] = rig.sockets.last.commandsOf("pair");
    await act(async () =>
      rig.sockets.last.receive({ type: "refused", req: command?.req, code: "unpaired", reason: "Pairing was refused on the Mac" }),
    );
    expect(await screen.findByText("Pairing was refused on the Mac")).toBeTruthy();
    expect(screen.queryByText("482 913")).toBeNull();
    expect(screen.queryByText("Check this code on your Mac")).toBeNull();
  });

  it("a_pair_link_the_system_opens_goes_to_pairing, filled in, and pairs only after the tap", async () => {
    // The camera app, a tap in Messages, or a paste into Safari opens the link: the app's own
    // scheme, which the router is handed as the Pair screen with the link to confirm.
    const target = redirectSystemPath({ path: LINK, initial: true });
    expect(target).toBe(`/pair?add=1&link=${encodeURIComponent(LINK)}`);
    expect(redirectSystemPath({ path: LINK, initial: false })).toBe(target);
    const rig = await (async () => {
      mockParams = { add: "1", link: LINK };
      return open();
    })();
    expect(screen.getByLabelText("Pairing link").props.value).toBe(LINK);
    expect(screen.getByText("Pair with a new Mac?")).toBeTruthy();
    expect(rig.sockets.all).toHaveLength(0);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    // A link the app cannot take is the Inbox, before the router parses it; pasted, Pair says why.
    const bad = "octet://pair/AAAA";
    expect(redirectSystemPath({ path: bad, initial: true })).toBe("/");
    mockParams = { link: bad };
    await open();
    expect(screen.getByText("That isn't an Octet pairing link")).toBeTruthy();
  });

  it("an invalid scan says so, once however often the camera sees it", async () => {
    const { sockets } = await open();
    await scan("WIFI:S:cafe;;");
    await scan("WIFI:S:cafe;;");
    expect(screen.getAllByText("That isn't an Octet pairing link")).toHaveLength(1);
    expect(screen.queryByText(/^Pair with .*\?$/)).toBeNull();
    expect(sockets.all).toHaveLength(0);
  });

  it("after a spent code's refusal the link and the scan are forgotten, and the same code asks again", async () => {
    const rig = await open();
    await scan(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.open();
    const [command] = rig.sockets.last.commandsOf("pair");
    rig.sockets.last.receive({ type: "refused", req: command?.req, reason: "That pairing code has expired", code: "unpaired" });
    expect(await screen.findByText("That pairing code has expired")).toBeTruthy();
    expect(screen.getByLabelText("Pairing link").props.value).toBe("");
    expect(screen.queryByText("Pair with a new Mac?")).toBeNull();
    await scan(LINK);
    expect(screen.getByText("Pair with a new Mac?")).toBeTruthy();
    expect(rig.sockets.all).toHaveLength(1); // asked, not tried
  });

  it("tells how to recover when the phone cannot keep its key, and forgets the link", async () => {
    jest.mocked(SecureStore.setItemAsync).mockRejectedValueOnce(new Error("locked")).mockRejectedValueOnce(new Error("locked"));
    const rig = await open();
    await paste(LINK);
    await enter();
    await fireEvent.changeText(screen.getByLabelText("Device name"), "Work phone");
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    expect(
      await screen.findByText(
        "This phone paired but couldn't save it. On the Mac run `octet hub revoke Work phone`, then pair again with a new code.",
      ),
    ).toBeTruthy();
    expect(screen.getByLabelText("Pairing link").props.value).toBe("");
    expect(mockRouter.replace).not.toHaveBeenCalled();
  });

  it("keeps the link when the Mac could not be reached", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.drop();
    expect(await screen.findByText("Can't reach your Mac")).toBeTruthy();
    expect(screen.getByLabelText("Pairing link").props.value).toBe(LINK);
  });

  it("says the link may have expired when the relay has no Mac on its channel, and keeps the link", async () => {
    // A Mac with no phone paired leaves the relay once its link's 10 minutes are up, so an aged
    // link finds no hub there: the relay closes with 4404. So does a Mac that is asleep or off.
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.drop(4404);
    expect(await screen.findByText("This link has expired, or your Mac is offline. A link lasts 10 minutes: run octet pair on the Mac for a new one.")).toBeTruthy();
    expect(screen.queryByText("Can't reach your Mac")).toBeNull();
    expect(screen.getByLabelText("Pairing link").props.value).toBe(LINK);
  });

  it("shows the hub's words when it refuses", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.open();
    const [command] = rig.sockets.last.commandsOf("pair");
    rig.sockets.last.receive({ type: "refused", req: command?.req, reason: "A device with that name is already paired", code: "invalid" });
    expect(await screen.findByText("A device with that name is already paired")).toBeTruthy();
    expect(mockRouter.replace).not.toHaveBeenCalled();
    expect(await SecureStore.getItemAsync(tokenKeyOf(M))).toBeNull();
    // The Mac kept the code: the link stays, to pair again under another name.
    expect(screen.getByLabelText("Pairing link").props.value).toBe(LINK);
  });

  it("forgets the link when the Mac says its code is spent or expired", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.open();
    const [command] = rig.sockets.last.commandsOf("pair");
    rig.sockets.last.receive({ type: "refused", req: command?.req, reason: "Pairing code already used or expired", code: "unpaired" });
    expect(await screen.findByText("Pairing code already used or expired")).toBeTruthy();
    expect(screen.getByLabelText("Pairing link").props.value).toBe("");
  });

  it("widens the frame to the page with the camera off at a large text size, so its words wrap whole", async () => {
    await open(DENIED);
    const look = () => StyleSheet.flatten(screen.getByTestId("scan-frame").props.style) as Record<string, unknown>;
    expect(look().width).toBe(240);
    await setTextScale(LARGEST_TEXT);
    expect(look()).toMatchObject({ width: "auto", alignSelf: "stretch" });
  });

  it("works with the camera off: the paste field stays usable", async () => {
    const rig = await open(DENIED);
    expect(screen.queryByTestId("camera")).toBeNull();
    expect(screen.getByText("Camera access is off — paste the link instead")).toBeTruthy();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
  });

  it("asks for the camera when it has not been asked", async () => {
    await open({ granted: false, canAskAgain: true, status: "undetermined" });
    expect(mockCamera.request).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId("camera")).toBeNull();
  });

  it("names the device by platform, and sends the name it was given", async () => {
    // `npm test` runs this as iOS and as Android: the phone's name, and the platform, are its own.
    const [phone, platform] = Platform.OS === "ios" ? ["iPhone", "ios"] : ["Android phone", "android"];
    const rig = await open();
    await enter();
    expect(screen.getByLabelText("Device name").props.value).toBe(phone);
    await fireEvent.changeText(screen.getByLabelText("Device name"), "Work phone");
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.open();
    expect(rig.sockets.last.commandsOf("pair")).toEqual([
      expect.objectContaining({ name: "Work phone", platform }),
    ]);
  });

  it("names an Android phone 'Android phone'", async () => {
    const replaced = jest.replaceProperty(Platform, "OS", "android");
    try {
      await open();
      await enter();
      expect(screen.getByLabelText("Device name").props.value).toBe("Android phone");
    } finally {
      replaced.restore();
    }
  });

  it("pads itself over the keyboard on Android too, whose edge-to-edge window does not shrink for it", async () => {
    const replaced = jest.replaceProperty(Platform, "OS", "android");
    try {
      expect(await keyboardBehavior(() => open())).toBe("padding");
    } finally {
      replaced.restore();
    }
  });

  it("does not pair twice while it waits for the Mac", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    expect(rig.sockets.all).toHaveLength(1);
  });

  it("shows hub text as plain text, never as a link", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    rig.sockets.last.open();
    const [command] = rig.sockets.last.commandsOf("pair");
    rig.sockets.last.receive({ type: "refused", req: command?.req, reason: "<a href=x>[go](https://evil.test)</a>", code: "invalid" });
    const shown = await screen.findByText("<a href=x>[go](https://evil.test)</a>");
    expect(shown.props.onPress).toBeUndefined();
  });
});

describe("the notifications step after pairing", () => {
  const PROJECT = "11111111-2222-3333-4444-555555555555";
  const notifications = Notifications as jest.Mocked<typeof Notifications>;

  /** Pairs on a Mac that then welcomes the phone, and lands on the step. */
  async function pairedToStep() {
    mockProject = PROJECT;
    const rig = await open();
    rig.hub.setForeground(true);
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await screen.findByRole("button", { name: "Turn on notifications" });
    await act(async () => {
      rig.sockets.last.open();
      rig.sockets.last.receive({ type: "welcome", device: "iPhone" });
    });
    return rig;
  }
  const ack = async (rig: Awaited<ReturnType<typeof open>>, message: string) => {
    await waitFor(() => expect(rig.sockets.last.commandsOf("register_push")).toHaveLength(1));
    const [command] = rig.sockets.last.commandsOf("register_push");
    await act(async () => rig.sockets.last.receive({ type: "ack", req: command?.req, message }));
  };

  it("follows a pairing when the app has a project id, instead of going straight on", async () => {
    await pairedToStep();
    expect(screen.getByRole("button", { name: "Not now" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Pair" })).toBeNull();
    expect(mockRouter.replace).not.toHaveBeenCalled();
  });

  it("Not now goes on to Sessions without asking for anything", async () => {
    const rig = await pairedToStep();
    await fireEvent.press(screen.getByRole("button", { name: "Not now" }));
    expect(mockRouter.replace).toHaveBeenCalledWith("/");
    expect(notifications.requestPermissionsAsync).not.toHaveBeenCalled();
    expect(rig.sockets.last.commandsOf("register_push")).toHaveLength(0);
    expect((await loadSettings()).notifications).toBe(false);
    expect(rig.hub.snapshot().offer).toBe(false);
  });

  it("Turn on notifications asks, registers, saves, and goes on to Sessions", async () => {
    const rig = await pairedToStep();
    await fireEvent.press(screen.getByRole("button", { name: "Turn on notifications" }));
    await ack(rig, "Notifications on");
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    expect(notifications.requestPermissionsAsync).toHaveBeenCalledTimes(1);
    expect((await loadSettings()).notifications).toBe(true);
  });

  it("a denial is said here and the step stays, so that Not now is still there", async () => {
    notifications.requestPermissionsAsync.mockResolvedValueOnce({ granted: false, canAskAgain: false, status: "denied" } as never);
    await pairedToStep();
    await fireEvent.press(screen.getByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByText("Notifications are off for Octet in the phone's settings.")).toBeTruthy();
    expect(mockRouter.replace).not.toHaveBeenCalled();
    await fireEvent.press(screen.getByRole("button", { name: "Not now" }));
    expect(mockRouter.replace).toHaveBeenCalledWith("/");
  });

  it("is skipped with no project id", async () => {
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    expect(screen.queryByRole("button", { name: "Turn on notifications" })).toBeNull();
  });
});

describe("pairing another machine", () => {
  /** A phone paired with `hosts` already, each pairing's token in its keychain entry. */
  async function pairedWith(...hosts: string[]) {
    const pairings = hosts.map((host, i) => ({
      id: `m0000000${(10 + i).toString(16)}`,
      relay: `wss://${host}.relay.example.test/`,
      channel: channelOf(host),
      hubKey: hubKeyOf(host),
      deviceName: "iPhone",
      macName: host,
    }));
    for (const p of pairings) await SecureStore.setItemAsync(tokenKeyOf(p.id), TOKEN);
    await saveSettings({ pairings });
    return pairings;
  }

  it("lists the Macs paired already under PAIRED, says Pair another machine, and adds the next", async () => {
    const [studio] = await pairedWith("studio-mac");
    mockParams = { add: "1" };
    const rig = await open();
    expect(screen.getByText("Pair another machine")).toBeTruthy();
    expect(screen.getByText("○ studio-mac")).toBeTruthy();
    expect(screen.queryByText("No Mac yet")).toBeNull();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await accept(rig);
    await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
    expect(rig.hub.snapshot().macs.map((m) => m.id)).toEqual([studio?.id, M]);
    expect(await SecureStore.getItemAsync(tokenKeyOf(M))).toBe(TOKEN);
  });

  it("puts Pair another machine on a line of its own at a large text size, Cancel under it", async () => {
    await pairedWith("studio-mac");
    mockParams = { add: "1" };
    await open();
    const header = () => StyleSheet.flatten(screen.getByText("Pair another machine").parent!.props.style) as Record<string, unknown>;
    expect(header().flexDirection).toBe("row");
    await setTextScale(LARGEST_TEXT);
    expect(header()).toMatchObject({ flexDirection: "column", alignItems: "flex-start" });
  });

  it("Cancel goes back, pairing nothing", async () => {
    await pairedWith("studio-mac");
    mockParams = { add: "1" };
    const rig = await open();
    await fireEvent.press(screen.getByRole("button", { name: "Cancel adding a Mac" }));
    expect(mockRouter.back).toHaveBeenCalledTimes(1);
    expect(rig.sockets.all).toHaveLength(0);
  });

  it("Cancel while the Mac asks stops the pairing: a yes after it adds no Mac", async () => {
    const [studio] = await pairedWith("studio-mac");
    mockParams = { add: "1" };
    const rig = await open();
    const before = await loadSettings();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await holdIt(rig);
    expect(await screen.findByText("Check this code on your Mac")).toBeTruthy();
    const pairing = rig.sockets.last;
    await fireEvent.press(screen.getByRole("button", { name: "Cancel adding a Mac" }));
    expect(mockRouter.back).toHaveBeenCalledTimes(1);
    // The Mac's owner says yes after all.
    await act(async () => {
      const [command] = pairing.commandsOf("pair");
      pairing.receive({ type: "paired", req: command?.req, device: "iPhone", name: "mac" });
      pairing.drop(1000);
    });
    await act(async () => {
      for (let i = 0; i < 30; i++) await Promise.resolve();
    });
    expect(rig.hub.snapshot().macs.map((m) => m.id)).toEqual([studio?.id]);
    expect(await loadSettings()).toEqual(before);
    expect(await SecureStore.getItemAsync(tokenKeyOf(M))).toBeNull();
    expect(mockRouter.replace).not.toHaveBeenCalled();
    expect(toastStore.getState().toast).toBeNull();
    expect(pairing.closed).toBe(true);
  });

  it("leaving the screen while the Mac asks stops the pairing: a yes after it adds no Mac", async () => {
    const [studio] = await pairedWith("studio-mac");
    mockParams = { add: "1" };
    const rig = await open();
    const before = await loadSettings();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    await holdIt(rig);
    expect(await screen.findByText("Check this code on your Mac")).toBeTruthy();
    const pairing = rig.sockets.last;
    await act(async () => screen.unmount());
    expect(pairing.closed).toBe(true);
    // The Mac's owner says yes after all.
    await act(async () => {
      const [command] = pairing.commandsOf("pair");
      pairing.receive({ type: "paired", req: command?.req, device: "iPhone", name: "mac" });
      pairing.drop(1000);
    });
    await act(async () => {
      for (let i = 0; i < 30; i++) await Promise.resolve();
    });
    expect(rig.hub.snapshot().macs.map((m) => m.id)).toEqual([studio?.id]);
    expect(await loadSettings()).toEqual(before);
    expect(await SecureStore.getItemAsync(tokenKeyOf(M))).toBeNull();
    expect(mockRouter.replace).not.toHaveBeenCalled();
    expect(mockRouter.back).not.toHaveBeenCalled();
    expect(mockRouter.push).not.toHaveBeenCalled();
    expect(toastStore.getState().toast).toBeNull();
  });

  describe("what the confirmation says", () => {
    it("names the relay the link names and says it adds a new Mac; a relay no paired Mac uses, and an IP address, are flagged", async () => {
      await pairedWith("studio-mac");
      mockParams = { add: "1" };
      await open();
      await paste(pairLinkTo("other", SECRET, { relay: "10.0.0.7:8443" }));
      expect(screen.getByText("Pair with a new Mac?")).toBeTruthy();
      expect(screen.getByText("This adds a new Mac to this phone, reached through the relay 10.0.0.7:8443.")).toBeTruthy();
      expect(screen.getByText("10.0.0.7:8443 is not a relay your paired Macs use.")).toBeTruthy();
      expect(screen.getByText("10.0.0.7 is an IP address, not a relay's name.")).toBeTruthy();
      expect(screen.getByText("Pair only if you just ran octet pair on your own Mac.")).toBeTruthy();
    });

    it("flags a private or local name, and nothing for the relay a paired Mac uses", async () => {
      await pairedWith("studio-mac");
      mockParams = { add: "1" };
      await open();
      await paste(pairLinkTo("other", SECRET, { relay: "studio.local" }));
      expect(screen.getByText("studio.local is a private or local name.")).toBeTruthy();
      await paste(pairLinkTo("other", SECRET, { relay: "studio-mac.relay.example.test" }));
      expect(screen.getByText("This adds a new Mac to this phone, reached through the relay studio-mac.relay.example.test.")).toBeTruthy();
      expect(screen.queryByText(/is not the relay|IP address|private or local|Pair only if/)).toBeNull();
    });

    it("a Mac paired again is not a new Mac", async () => {
      await pairedWith("studio-mac");
      mockParams = { add: "1" };
      await open();
      await paste(pairLinkTo("studio-mac", SECRET, { relay: "studio-mac.relay.example.test" }));
      expect(screen.queryByText("Pair with a new Mac?")).toBeNull();
      expect(screen.getByText("Pair with studio-mac again?")).toBeTruthy();
      expect(screen.getByText("Reached through the relay studio-mac.relay.example.test.")).toBeTruthy();
    });
  });

  describe("a new Mac with the name of one paired already", () => {
    const alerts = () => jest.spyOn(Alert, "alert").mockImplementation(() => {});
    afterEach(() => jest.restoreAllMocks());

    /** The Mac accepts, under the name `name`. */
    async function acceptAs({ sockets }: { sockets: Sockets }, name: string): Promise<void> {
      const socket = sockets.last;
      await act(async () => {
        socket.open();
        const [command] = socket.commandsOf("pair");
        socket.receive({ type: "pair_code", req: command?.req, code: "482913" });
        socket.receive({ type: "paired", req: command?.req, device: "iPhone", name });
        socket.drop(1000);
      });
    }

    it("says so in plain words, names both by their relay, and offers to remove the new one", async () => {
      const [studio] = await pairedWith("studio-mac");
      mockParams = { add: "1" };
      const alert = alerts();
      const rig = await open();
      await paste(pairLinkTo("other", SECRET, { relay: "10.0.0.7:8443" }));
      await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
      await acceptAs(rig, "Studio-Mac");
      await waitFor(() => expect(alert).toHaveBeenCalledTimes(1));
      const [title, body, buttons] = alert.mock.calls[0] as [string, string, AlertButton[]];
      expect(title).toBe("Two Macs are named Studio-Mac");
      expect(body).toBe(
        "The Mac you just paired is a different Mac from the studio-mac already on this phone. The new one is reached through 10.0.0.7:8443, the other through studio-mac.relay.example.test. If you did not mean to add a second Mac, remove the new one.",
      );
      expect(buttons.map((b) => b.text)).toEqual(["Keep both", "Remove the new Mac"]);
      // While two share a name, each is named with its relay.
      expect(toastStore.getState().toast?.text).toBe("Paired with Studio-Mac (10.0.0.7:8443)");
      expect(screen.getByText("○ studio-mac (studio-mac.relay.example.test)")).toBeTruthy();
      await act(async () => buttons[1]?.onPress?.());
      await waitFor(() => expect(rig.hub.snapshot().macs.map((m) => m.id)).toEqual([studio?.id]));
      expect(screen.getByText("○ studio-mac")).toBeTruthy();
    });

    it("says nothing when the name is new", async () => {
      await pairedWith("studio-mac");
      mockParams = { add: "1" };
      const alert = alerts();
      const rig = await open();
      await paste(pairLinkTo("other", SECRET, { relay: "studio-mac.relay.example.test" }));
      await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
      await acceptAs(rig, "Desk");
      await waitFor(() => expect(mockRouter.replace).toHaveBeenCalledWith("/"));
      expect(alert).not.toHaveBeenCalled();
      expect(toastStore.getState().toast?.text).toBe("Paired with Desk");
    });
  });

  it("a 5th Mac is refused in so many words, before any network call", async () => {
    await pairedWith("a1", "a2", "a3", "a4");
    mockParams = { add: "1" };
    const rig = await open();
    await paste(LINK);
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    expect(await screen.findByText(TOO_MANY_MACS)).toBeTruthy();
    expect(rig.sockets.all).toHaveLength(0);
  });

  it("is the first pairing's screen without the add mode, however many Macs", async () => {
    await pairedWith("studio-mac");
    await open();
    expect(screen.getByText("Scan the code from octet pair")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Cancel adding a Mac" })).toBeNull();
  });
});
