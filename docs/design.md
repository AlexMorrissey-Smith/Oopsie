# Oopsie design

The mockups live in the Claude Design canvas "Oopsie — app screens". This file is the source of truth for tokens and rules; `crates/ui-kit/src/theme.rs` mirrors it.

## Who it's for

A photographer with almost no technical knowledge, under stress, who just lost photos. Every screen asks one question or does one job, in plain words.

## Tokens (dark, the default)

| Token | Value | Use |
|---|---|---|
| `window` | `#1E1E1E` | Window background (Alter's panel grey) |
| `title_bar` | `#191919` | Title bar, bottom action bar |
| `raised` | `#262628` | Hover rows, folder box |
| `object` | `#2C2C2E` | The drawn card, stick and Mac bodies |
| `object_detail` | `#3A3A3C` | Card ridges, unread map squares |
| `object_metal` | `#8E8E90` | Lock switch, USB plug |
| `label` | `#D8D6D0` | Paper label on the drawn card |
| `text` | `#F1F1F1` | Headings |
| `text_body` | `#ECECEC` / `#CFCFCF` | Body text |
| `text_dim` | `#A9A9A9` | Secondary text |
| `text_faint` | `#8D8D8D` | Hints, footers |
| `accent` | `#EFAE45` | The one primary button per screen, found photos on the map, progress |
| `accent_ink` | `#1A1A1A` | Text on the accent |
| `map_checked` | `#5A4A2C` | Map squares already read |
| `map_bad` | `#D8574B` | Map squares that couldn't be read |
| `warning_text` | `#F0C27A` | "Partly damaged" tags |

Type: the system font (SF Pro on macOS). Headline 40/46 weight 650 at -0.8 tracking; results headline 32/38; answer rows 22/30 weight 500; body 17/25 or 15/22; small 14/20 and 13.

Radii: buttons 11, rows 12, panels 14, the drawn card 10–12 with a notched corner.

## The signature: the card map

The memory card is drawn as a real object: a notched body, a paper label with the volume name and capacity, and a lock switch. While Oopsie looks through a card, the label area becomes a grid of squares. Each square is a slice of the card. Dim means checked, bright means photos were found there, white is where Oopsie is reading now, and red means that part couldn't be read. The same map is used for scanning, for safe copies of failing drives, and on the start screen as the card itself.

## Screens

1. Start: "Where were your files?" The likely drive (a memory card) is drawn large with its chance and one button. Other places sit in a quiet list. The "don't use the card" advice sits in the footer as a plain sentence.
2. What happened: four spoken answers as big rows, plus "I'm not sure. Just look."
3. Permission: explains the macOS password prompt before it appears, with a drawing of it.
4. Looking: the card map, a progress bar, big counts, "See what's found so far", Pause, Stop.
5. Your photos: a contact sheet grouped by the day taken, with camera file names. Nothing is chosen at first: the person clicks photos, chooses a whole day, or chooses all that open fine. One button: "Get my photos back".
6. Where to save: a destination already filled in (`Pictures/Recovered by Oopsie/<date>`), free space, two options.
7. Done: count saved, Show in Finder, what couldn't be saved and why, and when it's safe to use the card again.
8. Struggling drive: the map with red squares, "Make a safe copy first", and when to go to a lab.
9. This Mac: honest low chances, with Trash, Time Machine, snapshots and Photos as better places to look.

## Anti-slop rules

These are the common tells of generated interfaces. None of them appear in Oopsie.

- No gradients, glows, aurora backgrounds or glassy blur.
- No purple, indigo or blue-purple accents. One accent, used for one primary action per screen and for the map.
- No Inter or other default web fonts. Use the platform's own system font.
- No emoji. Icons are drawn objects or simple stroke icons.
- No grids of identical cards and no cards inside cards. Use hierarchy: the likely choice is big, the rest is a quiet list.
- No decorative status dots or badges. A state is a sentence ("Good chance of getting photos back").
- No all-caps eyebrow labels, no "A · B · C" meta strings, no arrows appended to buttons.
- No filler or generic copy. Every sentence tells the user something true or what to do next.
- Every number shown is real data (counts, sizes, file names), never decoration.
