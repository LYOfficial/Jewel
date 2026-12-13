import type { Metadata } from "next";
import "./globals.css";

export const metadata: Metadata = {
  title: "Jewel",
  description: "Agent 编辑、审校、合并、部署一体化代码托管平台",
};

export default function RootLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  return (
    <html lang="zh-CN">
      <body>{children}</body>
    </html>
  );
}
