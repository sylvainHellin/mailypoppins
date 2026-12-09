import { lazyView } from "@/components/shell/lazy";
import { useFocusLoaded } from "@/components/views/focusLoaded";
import { ViewLoading } from "@/components/views/ViewLoading";
import type { View } from "@/app/state";

// Each view is its own chunk (components/shell/lazy.tsx).
const CalendarView = lazyView(
  () => import("@/components/calendar/CalendarView").then((m) => m.CalendarView),
  <ViewLoading label="calendar" />,
);
const ContactsView = lazyView(
  () => import("@/components/contacts/ContactsView").then((m) => m.ContactsView),
  <ViewLoading label="contacts" />,
);
const SettingsView = lazyView(
  () => import("@/components/settings/SettingsView").then((m) => m.SettingsView),
  <ViewLoading label="settings" />,
);

/**
 * The full-pane view in place of the list and the reader. Each M4 unit swaps
 * its view's placeholder for its own component here.
 */
export function ViewHost({ view }: { view: Exclude<View, "mail"> }) {
  const onLoaded = useFocusLoaded();
  switch (view) {
    case "contacts":
      return <ContactsView onLoaded={onLoaded} />;
    case "calendar":
      return <CalendarView onLoaded={onLoaded} />;
    case "settings":
      return <SettingsView onLoaded={onLoaded} />;
  }
}
