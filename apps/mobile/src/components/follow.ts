// Sticking a transcript to its bottom while output streams, unless the user scrolled up.
//
// The list follows the output until the user drags it away from the bottom; while it follows,
// every change of the content's size (a new row, a streaming row getting taller, or an old row
// dropped at the entry limit, reported by the scroll view's onContentSizeChange after layout),
// and every change of the list's own height (the keyboard or a card taking room, reported by
// onLayout of the view it fills), scrolls to the end without animation. Scrolled up, nothing
// moves. Only new output shows the "New output below" pill: the list's last entry
// changed (a new one, or the streaming one grew). Content that merely got taller (a group
// opened, FlashList replacing estimated sizes with measured ones) does not. The pill, or the
// user scrolling back down, follows again. Only a drag or a fling can stop following, so the
// list's own scrolling (to the end, or keeping the visible rows in place as old ones are dropped
// above) never does.
import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import type { LayoutChangeEvent, NativeScrollEvent, NativeSyntheticEvent } from "react-native";

/** Within this many points of the bottom counts as at the bottom. */
export const NEAR_BOTTOM = 64;

interface Scrollable {
  scrollToEnd(params?: { animated?: boolean }): unknown;
}

export interface Follow {
  /** New output arrived while scrolled up. */
  below: boolean;
  /** Scrolls to the end and follows again (the pill). */
  jump: () => void;
  onScroll: (e: NativeSyntheticEvent<NativeScrollEvent>) => void;
  onScrollBeginDrag: () => void;
  onScrollEndDrag: () => void;
  onMomentumScrollBegin: () => void;
  onMomentumScrollEnd: () => void;
  onContentSizeChange: (width: number, height: number) => void;
  /** For the view the list fills: its height changed (the keyboard, a card, a menu took room). */
  onLayout: (e: LayoutChangeEvent) => void;
}

/** `last` is the list's last entry: a different one while scrolled up is new output, and shows
 * the pill. */
export function useFollow(list: RefObject<Scrollable | null>, last: unknown): Follow {
  const following = useRef(true);
  const touching = useRef(false);
  /** The pill's animated scroll is on its way down: a fling Android reports for it is not the user's. */
  const jumping = useRef(false);
  const height = useRef(0);
  const [below, setBelow] = useState(false);

  const toEnd = useCallback(
    (animated: boolean) => {
      void list.current?.scrollToEnd({ animated });
    },
    [list],
  );

  const onScroll = useCallback((e: NativeSyntheticEvent<NativeScrollEvent>) => {
    const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent;
    const gap = contentSize.height - (contentOffset.y + layoutMeasurement.height);
    if (gap <= NEAR_BOTTOM) {
      following.current = true;
      jumping.current = false;
      setBelow(false);
    } else if (touching.current && !jumping.current) {
      following.current = false;
    }
  }, []);

  const onScrollBeginDrag = useCallback(() => {
    touching.current = true;
    jumping.current = false; // a finger on the list is the user's, whatever was scrolling
  }, []);
  const onMomentumScrollBegin = useCallback(() => {
    touching.current = true;
  }, []);
  const onScrollEndDrag = useCallback(() => {
    touching.current = false;
  }, []);

  // Any change, not only growth: at the entry limit each new row drops one above, and when that
  // one was taller the content shrinks with the new row below the view. Scrolling to the end of
  // a shorter list is harmless.
  const onContentSizeChange = useCallback(
    (_width: number, h: number) => {
      const changed = h !== height.current;
      height.current = h;
      if (changed && following.current) toEnd(false);
    },
    [toEnd],
  );

  // The list's room changed with no new content (the keyboard opened, the Permission card or a
  // note showed): FlashList keeps its offset, so the last lines would slide under what took the
  // room. Following, the end stays in view.
  const area = useRef(0);
  const onLayout = useCallback(
    (e: LayoutChangeEvent) => {
      const h = e.nativeEvent.layout.height;
      const changed = h !== area.current;
      area.current = h;
      if (changed && following.current) toEnd(false);
    },
    [toEnd],
  );

  // New output while scrolled up: the pill. (The first render is not news.)
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    if (!following.current) setBelow(true);
  }, [last]);

  const jump = useCallback(() => {
    following.current = true;
    jumping.current = true;
    setBelow(false);
    toEnd(true);
  }, [toEnd]);

  return {
    below,
    jump,
    onScroll,
    onScrollBeginDrag,
    onScrollEndDrag,
    // A fling is the user's too.
    onMomentumScrollBegin,
    onMomentumScrollEnd: onScrollEndDrag,
    onContentSizeChange,
    onLayout,
  };
}
