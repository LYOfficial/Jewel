# ADR 0004: Choose React and TypeScript for the SPA

- 状态：已决定
- 背景：原型要求 SPA、响应式、多页面实时交互和构建后嵌入 Rust 二进制。
- 选项：React + TypeScript + Vite；Next.js 静态导出；Svelte；服务端 HTML。
- 结论：采用 React + TypeScript 和 Next.js 静态导出，保留客户端 hash 路由。构建时使用 Node.js，运行时由 Rust 主二进制嵌入 `web/dist`；原型只作为视觉基准，不复制入仓库。
- 代价：需要维护前端构建链和 bundle 体积预算。
