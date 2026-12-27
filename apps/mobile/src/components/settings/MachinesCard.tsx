import { useRouter } from "expo-router";
import { memo, useCallback, useState } from "react";
import { Text, TextInput, View } from "react-native";

import { useAlive } from "../../hooks/useAlive";
import { useOneAtATime } from "../../hooks/useSingleFlight";
import { useFleet, type MacInfo } from "../../fleet";
import { MAC_NAME_CHARS, MAX_MACS, cleanMacName, isolateName, macLabel, machineWords } from "../../macs";
import { NOT_SAVED } from "../../persist";
import { useLinkState, useTried } from "../../store";
import { type, useTheme } from "../../theme";
import { Button, Card, StatusLine } from "../../ui";
import { confirmUnpair } from "../../unpair";
import { styles } from "./styles";

/** Under "+ Pair another machine" when it is off. */
const MACS_FULL = `${MAX_MACS} Macs is the most`;

interface MachinesCardProps {
  /** The paired Macs, in order. */
  macs: MacInfo[];
  /** This phone's name, as the Macs are told it. */
  phone: string;
}

/** Machines: each paired Mac (to rename or unpair), this phone's name, and "+ Pair another
 * machine", off at the most Macs a phone pairs with. */
export const MachinesCard = memo(function MachinesCard({ macs, phone }: MachinesCardProps) {
  const theme = useTheme();
  const router = useRouter();
  const fleet = useFleet();

  const rename = useCallback((mac: string, name: string) => fleet.rename(mac, name), [fleet]);
  // Only that Mac goes: its sessions, views, drafts and toasts leave the phone, and the screens
  // showing them go back to the Inbox. The last one going shows Pair.
  const unpair = useCallback((mac: MacInfo) => confirmUnpair(macLabel(mac, macs), () => void fleet.unpair(mac.id)), [fleet, macs]);
  const full = macs.length >= MAX_MACS;
  const addMac = useCallback(() => {
    if (!full) router.push({ pathname: "/pair", params: { add: "1" } });
  }, [full, router]);

  return (
    <Card title="Machines">
      {macs.length === 0 ? <Text style={[type.body, styles.row, { color: theme.muted }]}>Not paired</Text> : null}
      {macs.map((m, i) => (
        <MachineRow key={m.id} mac={m} label={macLabel(m, macs)} first={i === 0} onRename={rename} onUnpair={unpair} />
      ))}
      <View style={[styles.row, styles.rule, { borderTopColor: theme.edge }]}>
        <Text style={[type.body, { color: theme.muted }]}>This phone</Text>
        <Text numberOfLines={1} style={[type.body, styles.grow, styles.right, { color: theme.fg }]}>
          {phone}
        </Text>
      </View>
      <View style={[styles.rule, { borderTopColor: theme.edge }]}>
        <Button
          label="+ Pair another machine"
          accessibilityLabel="Pair another machine"
          variant="link"
          disabled={full}
          onPress={addMac}
          style={styles.add}
        />
        {full ? <Text style={[type.caption, styles.words, { color: theme.muted }]}>{MACS_FULL}</Text> : null}
      </View>
    </Card>
  );
});

interface MachineRowProps {
  mac: MacInfo;
  /** Its name as shown (`macLabel`): with its relay while another paired Mac has the same name. */
  label: string;
  /** The first row of its card: no rule above it. */
  first: boolean;
  /** Renames Mac `id`; false when the name was not kept. Stable. */
  onRename: (id: string, name: string) => Promise<boolean>;
  /** Asks, then unpairs `mac`. Stable. */
  onUnpair: (mac: MacInfo) => void;
}

/** One paired Mac: its name and its own link's state, its relay (muted) under it, and Rename and
 * Unpair. Rename opens a field in place: 1 to 40 characters, cleaned as the Fleet keeps them. */
const MachineRow = memo(function MachineRow({ mac, label, first, onRename, onUnpair }: MachineRowProps) {
  const theme = useTheme();
  const alive = useAlive();
  const [draft, setDraft] = useState<string | null>(null);
  const [error, setError] = useState(false);
  const hub = useLinkState(mac.id);
  const tried = useTried(mac.id);
  const online = hub === "ready";
  const name = draft === null ? null : cleanMacName(draft);

  const startRename = useCallback(() => {
    setError(false);
    setDraft(mac.macName);
  }, [mac.macName]);
  const cancel = useCallback(() => setDraft(null), []);
  const save = useCallback(async () => {
    if (name === null) return;
    const kept = await onRename(mac.id, name);
    if (!alive()) return;
    setDraft(null);
    setError(!kept);
  }, [alive, mac.id, name, onRename]);
  const onSave = useOneAtATime(save);
  const unpair = useCallback(() => onUnpair(mac), [mac, onUnpair]);

  return (
    <View testID={`machine-${mac.id}`} style={first ? null : [styles.rule, { borderTopColor: theme.edge }]}>
      <View style={styles.row}>
        <Text numberOfLines={1} style={[type.body, styles.grow, { color: online ? theme.fg : theme.muted }]}>
          <Text style={{ color: online ? theme.accent : theme.muted }}>{online ? "●" : "○"}</Text>
          {` ${isolateName(label)}`}
        </Text>
        <Text style={[type.body, { color: theme.muted }]}>{machineWords(hub, tried)}</Text>
      </View>
      <Text numberOfLines={1} style={[type.label, { color: theme.muted }]}>
        {mac.relay}
      </Text>
      {draft === null ? (
        <View style={styles.actions}>
          <Button label="Rename" accessibilityLabel={`Rename ${label}`} onPress={startRename} />
          <Button label="Unpair" accessibilityLabel={`Unpair ${label}`} onPress={unpair} />
        </View>
      ) : (
        <View style={styles.rename}>
          <TextInput
            style={[type.body, styles.field, { color: theme.fg, backgroundColor: theme.panel, borderColor: theme.edge }]}
            value={draft}
            onChangeText={setDraft}
            maxLength={MAC_NAME_CHARS}
            autoFocus
            autoCorrect={false}
            accessibilityLabel={`New name for ${mac.macName}`}
          />
          <View style={styles.actions}>
            <Button label="Save" accessibilityLabel="Save the name" variant="primary" disabled={name === null} onPress={onSave} />
            <Button label="Cancel" accessibilityLabel="Cancel renaming" onPress={cancel} />
          </View>
        </View>
      )}
      {error ? (
        <StatusLine text={NOT_SAVED} size="caption" style={styles.words} />
      ) : null}
    </View>
  );
});
