# Parked review findings: fix/card-links-in-place (2 Dec 2026)

- 2026-12-02: Shrinking a wide Questions group below 760 px (or zooming another group) while a peek is open hides the peek but keeps it mounted (terminal peek keeps polling; panel keeps its claim on the frame). web/src/styles.css:6753. Parked: needs a resize mid-peek; not hit in normal use.
- 2026-12-02: Peek cleanup tracks only the card id: a PR reposted (or a question answered from another window) while peeked keeps the old peek; Back cannot refocus a removed option. web/src/components/PrsView.tsx:147, QuestionsView.tsx:92. Parked: rare race, Back still closes it.
- 2026-12-02: Esc does nothing from inside a peeked Web Preview iframe, or from the PR strip during a merge countdown with a peek open. web/src/components/CardPeek.tsx:35. Parked: the Back button still works.
- 2026-12-02: A peeked Web Preview's address bar stays writable and navigating persists through panel.navigate. web/src/panels/WebPreview.tsx:109. Parked: needs a deliberate edit inside the peek.
- 2026-12-02: A note peek can stay on "Reading the note..." after a reconnect while another client edits the note. web/src/card_peek.ts:127. Parked: reconnect mid-peek, P3.
