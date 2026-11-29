// Every colour is a theme token (themes.css), so one class works in every theme and mode.
const token = (name) => `rgb(var(--${name}) / <alpha-value>)`

// Every space is the one space (--space, themes.css), a multiple of it or a half, a third, a quarter or a fifth of it:
// p-1 is one space, gap-1/2 half of one, mt-2 two. Widths and heights keep Tailwind's own scale.
const space = {
	0: "0",
	"1/5": "var(--space-1-5)",
	"1/4": "var(--space-1-4)",
	"1/3": "var(--space-1-3)",
	"1/2": "var(--space-1-2)",
	1: "var(--space)",
	2: "var(--space-2)",
	3: "var(--space-3)",
	4: "var(--space-4)",
	5: "var(--space-5)",
	6: "var(--space-6)",
	8: "var(--space-8)",
}

export default {
	// blur.js adds the blur layers' classes itself, so it is scanned too.
	content: ["./src/**/*.rs", "./index.html", "./public/ui/**/*.js", "./public/notes/**/*.js", "./public/tour/**/*.js"],
	theme: {
		padding: space,
		margin: {...space, auto: "auto"},
		gap: space,
		space,
		inset: {...space, auto: "auto", full: "100%"},
		// The one rounding (--radius) for rounded rectangles; pills and circles are `rounded-full`.
		borderRadius: {none: "0", DEFAULT: "var(--radius)", full: "9999px"},
		extend: {
			colors: {
				bg: token("bg"),
				surface: token("surface"),
				text: token("text"),
				muted: token("muted"),
				faint: token("faint"),
				border: token("border"),
				accent: token("accent"),
				"accent-soft": token("accent-soft"),
				record: token("record"),
			},
			fontFamily: {
				// Geist, and Geist Mono for code: Polybius's own, the same for everyone (themes.css).
				sans: ["var(--font-sans)"],
				mono: ["var(--font-mono)"],
			},
		},
	},
	plugins: [],
}
