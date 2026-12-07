# Parked review findings: fix/pr-focus-crop-click (2 Dec 2026)

One Sol high review (correctness + reliability, UI): P1 0, P2 2, P3 3. Fixed: the `--before` e2e mode calling
checkPrCrops (it now runs only against the current build). Not a bug: an enlarged PR picture without a focus point
now opens the viewer on click, the intended match with question cards.

- 2026-12-02 | Keyboard: Enter on an enlarged crop, then Escape or Close, drops focus instead of returning it to the crop (the viewer's cleanup runs while the card is still inert). Shared viewer, same on question cards since the last change | web/src/components/PictureViewer.tsx:36 | parked: keyboard-only, not this change's cause
- 2026-12-02 | A focused PNG that passes the format check but fails to decode shows a viewer button that opens a broken image | web/src/components/QuestionsView.tsx:469 | parked: needs a corrupt upload, never seen
- 2026-12-02 | e2e covers one focused pair: not a second pair's index, an unavailable picture's button, focus on close, the active Before/After control, or keyboard scrolling of an enlarged crop | web/dev/e2e_card_pictures.ts:244 | parked: test depth
