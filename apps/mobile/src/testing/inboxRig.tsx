// For the Inbox's tests (src/screens/inbox.*.test.tsx): the routes it opens, its cards, the answers
// sent from them, and a Face ID prompt held open. Not imported by the app.
import { act, fireEvent, within } from "@testing-library/react-native";
import * as LocalAuthentication from "expo-local-authentication";
import { screen } from "expo-router/testing-library";
import { StyleSheet, Text } from "react-native";

import { ARM_MS } from "../approvals";
import { k } from "./keys";
import { flush } from "./ui";
import { type Rig } from "./screenRig";

export const auth = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;

export const ROUTES = {
  recent: () => <Text>Recent screen</Text>,
  new: () => <Text>New session screen</Text>,
  settings: () => <Text>Settings screen</Text>,
};

export const card = (id: string) => screen.getByTestId(`inbox-card-${k(id)}`);
export const inCard = (id: string) => within(card(id));
export const answers = (rig: Rig) => rig.sockets.all.flatMap((s) => s.commandsOf("answer"));
export const answered = (rig: Rig) => answers(rig).map(({ session, approval, allow }) => ({ session, approval, allow }));
export const style = (node: { props: { style?: unknown } }) => StyleSheet.flatten(node.props.style as never) as Record<string, unknown>;
export const tab = (name: RegExp | string) => screen.getByRole("tab", { name });

/** Makes the next Face ID prompt wait; returns what settles it. */
export const deferAuth = () => {
  let settle: (ok: boolean) => void = () => {};
  auth.authenticateAsync.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        settle = (ok) => resolve(ok ? { success: true } : { success: false, error: "user_cancel" });
      }),
  );
  return (ok = true) => act(async () => settle(ok));
};

/** Allow all of `n`, as a person does it: the bottom button, then, once armed, its sheet's button. */
export async function allowAll(n: number): Promise<void> {
  await fireEvent.press(screen.getByRole("button", { name: `Allow all ${n} once` }));
  await flush(ARM_MS);
  await fireEvent.press(screen.getByRole("button", { name: `Allow these ${n} once` }));
}
