# Visual review

Use the [shared foundation](../../packages/ui/src/styles.css) for common controls.
Keep branding and feature layout in the owning app. Compare matching dialogs in
both apps before introducing a new variant.

Review a laptop-sized viewport in light and dark themes and in forced colors.
Try long labels, validation errors, keyboard navigation and an open popover near
the bottom edge. Measure rendered dimensions. Native controls can exceed their
declared minimums. Keep actions reachable when only the content pane scrolls.

For a retained editor, switch tabs with an unfinished value. Check focus and
selection after moving a row. The [tab tests](../../packages/ui/src/EditorTabs.test.tsx)
cover keyboard behavior, but browser layout still needs visual review.
