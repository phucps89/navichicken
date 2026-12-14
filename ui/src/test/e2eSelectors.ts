/**
 * XPath of the visible workspace tab panel, for the E2E specs
 * (`activePanel` in ui/e2e/helpers.ts; checked in src/app/TabsHost.test.tsx).
 *
 * `TabsHost` renders one `role="tabpanel"` per tab as a direct child of
 * `<main>` and hides the inactive ones with `hidden`. Panels nested inside a
 * tab (the Redis tab's Keys / Console / Server views, result tabs) are Radix
 * tab panels, and a force-mounted one is never `hidden`, even inside a hidden
 * tab: the step under `<main>` must be `/`, never `//`.
 */
export const ACTIVE_TAB_PANEL_XPATH = "//main/*[@role='tabpanel'][not(@hidden)]";
