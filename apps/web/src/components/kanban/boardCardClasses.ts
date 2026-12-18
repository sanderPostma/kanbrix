/**
 * Card border as Tailwind utilities. A rule in board.css cannot set it: `:where(.board-card)`
 * loses to Tailwind's preflight reset (`* { border-width: 0 }`), and a more specific selector
 * would override the per-card `border-l-*` priority accent. The hover colour skips the left
 * side so the priority accent stays visible.
 */
export const BOARD_CARD_BORDER =
  "border border-border/85 hover:border-y-primary/45 hover:border-r-primary/45";
