# Usability check

Run this before every release, and after any change to a main-path screen.

## The person

They shoot weddings or holidays. They know how to copy photos off a card. They don't know what a partition, file system or sector is, and they shouldn't need to.

## The walkthrough

Read each main-path screen aloud. For each one, answer:

1. Can they say, in their own words, what the screen is asking?
2. Is there exactly one obvious thing to press?
3. Is every word one they'd use themselves? Check against the banned list below.
4. If something went wrong, does the screen say what to do next?
5. Could anything they press here change or damage the card? (It must not.)

## Banned words on the main path

`cargo xtask copy-lint` fails if any of these appear in main-path UI text: partition, file system, filesystem, sector, carve, carving, signature, exFAT, FAT32, NTFS, APFS, HFS, volume, mount, unmount, /dev, raw device, block, cluster, inode, MFT, scan mode, deep scan, quick scan, image file, byte, hex.

Words that are fine: card, memory card, USB drive, drive, this Mac, photos, videos, files, copy, safe copy, look, found, saved.
