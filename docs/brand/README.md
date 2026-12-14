# Tauminus brand assets

Source artwork for the Tauminus logo. Each logo ships as an SVG (the source
of truth) and a PNG with a transparent background, cropped to the artwork:
1600 × 1600 for the icons, 1084 × 1050 for the mark.

| Files | Use |
| --- | --- |
| `tauminus-icon-color.svg` / `.png` | Light tile with the blue gradient mark. The primary logo for docs and the web. |
| `tauminus-icon-mono.svg` / `.png` | App icon, dark tile with a white mark. For dark or monochrome contexts. |
| `tauminus-mark.svg` / `.png` | The "T" mark on its own, no tile. For headers, splash screens and docs. |

Brand gradient: `#61CAE2` → `#3A53A4` → `#51BBD6` on the bar, `#52C6DB` →
`#3A53A4` on the stem.

## Icon variants

`variants/` holds alternative app icons on the same tile and mark geometry.
Each is an SVG plus a roughly 1600 × 1600 transparent PNG, named
`tauminus-<mark>-<tile>`. The desktop app uses one of them,
`tauminus-black-grey`; the others are for themed builds, release channels or
marketing art.

| Variant | Mark | Tile |
| --- | --- | --- |
| `tauminus-white-blue` | White | Blue gradient (`#263D88` → `#0784C7`) |
| `tauminus-white-violet` | White | Indigo gradient (`#302F81` → `#1D1B4A`) |
| `tauminus-white-jade` | White | Jade gradient (`#0D766E` → `#074E3B`) |
| `tauminus-white-dawn` | White | Dawn gradient, teal to amber (`#4D3016` → `#143138` → `#8B451F` → `#FCBC80`) |
| `tauminus-black-grey` | Black | Light grey gradient (`#898A8E` → `#F4F4F5`) |
| `tauminus-black-dustgreen` | Black | Dusty green gradient (`#0D766E` → `#FAF8F5`) |
| `tauminus-glass-black` | Translucent outline | Black |
| `tauminus-glass-darkblue` | Translucent outline | Navy gradient (`#194174` → `#0C2545`) |
| `tauminus-glass-sky` | Translucent outline | Blue gradient (`#263D88` → `#0784C7`) |

The desktop app icons in `apps/desktop/src-tauri/icons/` are generated from
`variants/tauminus-black-grey.svg`. To regenerate them, run from
`apps/desktop`:

```sh
pnpm tauri icon ../../docs/brand/variants/tauminus-black-grey.svg -o <scratch>
pnpm tauri icon ../../docs/brand/variants/tauminus-black-grey.svg -o <scratch> -p 1024
```

Copy the files that `src-tauri/icons/` already holds from the first run.
Leave out the `android/` and `ios/` folders. Save the second run's
`1024x1024.png` as `source.png`.
