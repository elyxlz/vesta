// @vitest-environment jsdom
import { createElement, type ReactNode } from "react";
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { LINK_REFUSED } from "@/api/connection-link";
import { ToastProvider, useToast } from "./native-toast";

const kit = vi.hoisted(() => ({
  children: ({ children }: { children?: ReactNode }) => children,
}));

vi.mock("react-native", () => ({
  StyleSheet: { create: (styles: unknown) => styles },
  View: kit.children,
}));
vi.mock("@expo/vector-icons", () => ({ Ionicons: () => null }));
vi.mock("expo-glass-effect", () => ({
  GlassView: kit.children,
  isGlassEffectAPIAvailable: () => false,
}));
vi.mock("expo-haptics", () => ({
  NotificationFeedbackType: {},
  notificationAsync: async () => undefined,
}));
vi.mock("react-native-reanimated", () => {
  const motion = { duration: () => undefined };
  return {
    default: { View: kit.children },
    FadeInDown: motion,
    FadeOutUp: motion,
  };
});
vi.mock("react-native-safe-area-context", () => ({
  useSafeAreaInsets: () => ({ top: 0 }),
}));
vi.mock("react-native-screens", () => ({ FullWindowOverlay: kit.children }));
vi.mock("@/components/ui/Typography", () => ({ Text: kit.children }));
vi.mock("@/preferences/PreferencesProvider", () => ({
  usePreferences: () => ({ dark: false }),
}));

function show(message: string) {
  let toast: ReturnType<typeof useToast> | null = null;
  function Reader() {
    toast = useToast();
    return null;
  }
  const { container } = render(
    createElement(ToastProvider, null, createElement(Reader)),
  );
  act(() => toast?.showError(new Error(message)));
  const after = (ms: number) => {
    act(() => {
      vi.advanceTimersByTime(ms);
    });
    return container.textContent;
  };
  return { after };
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("shows a short message for four and a half seconds", () => {
  const { after } = show("Could not sign out");
  expect(after(4_400)).toBe("Could not sign out");
  expect(after(200)).toBe("");
});

it("keeps a long message long enough to read it", () => {
  const { after } = show(LINK_REFUSED);
  expect(after(8_000)).toBe(LINK_REFUSED);
  expect(after(1_500)).toBe("");
});
