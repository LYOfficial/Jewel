// SPDX-License-Identifier: GPL-3.0-or-later
import type { Config } from "tailwindcss";

const config: Config = {
  content: ["./src/**/*.{ts,tsx}"],
  theme: {
    extend: {
      fontFamily: {
        sans: ["Inter", "ui-sans-serif", "system-ui", "sans-serif"],
        mono: ["JetBrains Mono", "Cascadia Code", "Consolas", "monospace"],
      },
      boxShadow: { jewel: "0 1px 2px rgba(20,32,70,.04), 0 10px 28px rgba(20,32,70,.06)" },
      colors: { jewel: { blue: "#2f6bff", cyan: "#19b5c9", ink: "#18213a" } },
    },
  },
  plugins: [],
};

export default config;
