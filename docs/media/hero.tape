# shared dark OLED vhs styling header for deterministic CLI captures.
# driven offline by scripts/capture_media.py against a local mock release server.

Output docs/media/hero.png

Set Shell "bash"
Set Width 1280
Set Height 800
Set FontSize 18
Set Padding 28
Set WindowBar Colorful
Set BorderRadius 14
Set Margin 0
Set Framerate 30
Set TypingSpeed 40ms
Set Theme { "name": "khimaros-oled", "black": "#09090b", "red": "#f87171", "green": "#4ade80", "yellow": "#fbbf24", "blue": "#60a5fa", "magenta": "#c084fc", "cyan": "#22d3ee", "white": "#ececee", "brightBlack": "#52525b", "brightRed": "#fca5a5", "brightGreen": "#86efac", "brightYellow": "#fde68a", "brightBlue": "#93c5fd", "brightMagenta": "#d8b4fe", "brightCyan": "#67e8f9", "brightWhite": "#ffffff", "background": "#09090b", "foreground": "#ececee", "selection": "#232329", "cursor": "#ececee" }

Hide
Type "export PS1='$ '"
Enter
Type "clear"
Enter
Show

Type "reap query github.com/acme/tolaria"
Enter
Sleep 400ms

Type "reap query github.com/acme/tolaria/releases/tag/v1.2.0"
Enter
Sleep 400ms

Type "reap -n install github.com/acme/tolaria"
Enter
Sleep 1s
