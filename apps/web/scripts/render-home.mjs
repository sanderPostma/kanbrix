import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown, { defaultUrlTransform } from "react-markdown";
import { createServer } from "vite";

const pages = process.argv.includes("--pages");
const site = process.env.SITE_URL ? new URL(process.env.SITE_URL) : undefined;
if ((pages && !site) || (site && (
  !["https:", "http:"].includes(site.protocol) || site.username || site.password ||
  site.search || site.hash || (!pages && site.pathname !== "/")
))) {
  throw new Error(pages ? "Set SITE_URL to the GitHub Pages URL" : "SITE_URL must be the public HTTP(S) origin");
}

const pkg = JSON.parse(await readFile("package.json", "utf8"));
const today = new Date().toISOString().slice(0, 10);
const shell = await readFile("dist/index.html", "utf8");
const vite = await createServer({
  ...(pages ? { mode: "pages" } : {}),
  cacheDir: "node_modules/.vite-prerender",
  server: { middlewareMode: true, hmr: false, watch: null },
  appType: "custom",
  ssr: { resolve: { conditions: ["module", "module-sync", "import"] }, noExternal: ["react-router-dom", "react-router"] },
  optimizeDeps: { noDiscovery: true, include: [] },
});
try {
  const { StaticRouter } = await vite.ssrLoadModule("react-router-dom");
  const { LandingPage, LANDING_DESCRIPTION, LANDING_FAQS, LANDING_FEATURES } =
    await vite.ssrLoadModule("/src/pages/LandingPage.tsx");
  const base = vite.config.base;
  const canonical = site && new URL(base, site);
  const markup = renderToStaticMarkup(createElement(StaticRouter, {
    location: base,
    basename: base,
  }, createElement(LandingPage, { marketingOnly: pages })));
  let home = shell.replace('<div id="root"></div>', () => `<div id="root">${markup}</div>`);
  const image = canonical ? new URL(pages ? "kanban-board.png" : "kanbrix.svg", canonical).href : undefined;
  const softwareApp = {
    "@context": "https://schema.org",
    "@type": "SoftwareApplication",
    name: "Kanbrix",
    softwareVersion: pkg.version,
    applicationCategory: "BusinessApplication",
    applicationSubCategory: "ProjectManagementApplication",
    operatingSystem: "Web, Linux, Docker, Kubernetes",
    isAccessibleForFree: true,
    license: "https://www.gnu.org/licenses/agpl-3.0.en.html",
    codeRepository: "https://github.com/toozuuu/kanbrix",
    downloadUrl: "https://github.com/toozuuu/kanbrix/releases",
    keywords:
      "open source jira alternative, self-hosted software forge, self-hosted git hosting, self-hosted kanban, scrum board, rust issue tracker, docker compose project management, ci cd actions, oci registry, mcp server, keycloak sso, scim 2.0, agpl-3.0",
    memoryRequirements: "1 GB RAM minimum (prebuilt images); 2-4 GB RAM recommended for teams",
    storageRequirements: "10 GB SSD minimum; 40 GB+ NVMe SSD or S3 for Git repositories and packages",
    description: LANDING_DESCRIPTION,
    author: {
      "@type": "Organization",
      name: "Kanbrix",
      url: "https://github.com/toozuuu/kanbrix",
    },
    offers: {
      "@type": "Offer",
      price: "0",
      priceCurrency: "USD",
    },
    featureList: LANDING_FEATURES.map(({ title }) => title),
    ...(canonical ? { url: canonical.href } : {}),
    ...(image ? { screenshot: image } : {}),
  };
  const faqPage = {
    "@context": "https://schema.org",
    "@type": "FAQPage",
    mainEntity: LANDING_FAQS.map(({ question, answer }) => ({
      "@type": "Question",
      name: question,
      acceptedAnswer: { "@type": "Answer", text: answer },
    })),
  };
  const serializeLd = (data) => JSON.stringify(data).replaceAll("<", "\\u003c");
  const headTags = [
    `<script type="application/ld+json">${serializeLd(softwareApp)}</script>`,
    `<script type="application/ld+json">${serializeLd(faqPage)}</script>`,
  ];
  let robots = "User-agent: *\nAllow: /\n";
  const llmsLines = [
    "# Kanbrix",
    "",
    "> Open-source, self-hosted Jira alternative and software forge built with Rust (Axum), PostgreSQL, and React (AGPL-3.0).",
    "",
    "Kanbrix v1.4.0 gives engineering teams multi-board Kanban and Scrum, sprints, milestones, downloadable release assets, project docs with public sharing and highlight comments, native Git hosting (Smart HTTP, SSH keys, branch protection), Pull Requests with AI code review, self-hosted Kanbrix Actions CI/CD, a built-in OCI/npm/Cargo/generic package registry, ForgeFed federation, Enterprise SCIM 2.0, Keycloak OIDC SSO, a built-in AI Bot, an OAuth 2.1 / stdio MCP connector, a native Rust in-memory + Redis cache, a MariaDB compatibility bridge, and a zero-npm Rust WebAssembly frontend.",
    "",
    "## Hardware Requirements",
    "- Minimum (Starter / 1-15 users, prebuilt GHCR images): 1 vCPU (amd64 or arm64), 1 GB RAM, 10 GB SSD.",
    "- Recommended (Team / 15-100 users): 2 vCPU, 2-4 GB RAM, 40 GB NVMe SSD.",
    "- Organization (100+ users / Kubernetes Helm): 4+ vCPU, 8 GB RAM, 100 GB+ NVMe or S3/R2 object storage.",
    "- Building from source: 2+ vCPU and 4 GB RAM (or 2 GB RAM + 2 GB swap) for Rust/Vite compilation.",
    "",
    "## Key Links",
    `- Repository: https://github.com/toozuuu/kanbrix`,
    `- Releases: https://github.com/toozuuu/kanbrix/releases`,
    ...(canonical ? [`- Live Demo & Docs: ${canonical.href}`] : []),
  ];

  if (canonical && image) {
    const website = serializeLd({
      "@context": "https://schema.org",
      "@type": "WebSite",
      name: "Kanbrix",
      url: canonical.href,
      inLanguage: "en",
      description: LANDING_DESCRIPTION,
    });
    headTags.unshift(
      `<link rel="canonical" href="${canonical.href}">`,
      `<meta property="og:url" content="${canonical.href}">`,
      `<meta property="og:image" content="${image}">`,
      `<meta name="twitter:image" content="${image}">`,
      `<script type="application/ld+json">${website}</script>`,
    );
    const sitemapEntries = [
      { loc: canonical.href, priority: "1.0", changefreq: "weekly" },
    ];
    if (pages) {
      await copyFile(new URL("../../../docs/screenshots/kanban-board.png", import.meta.url), "dist/kanban-board.png");
      const guideLinks = {
        "DEPLOYMENT.md": "../install/",
        "IMPORT-FROM-JIRA.md": "../import-from-jira/",
        "GITHUB.md": "../github/",
        "COMPARE.md": "../compare/",
        "MCP.md": "../mcp/",
        "KEYCLOAK.md": "../keycloak-sso/",
        "ARCHITECTURE.md": "../architecture/",
        "screenshots/kanban-board.png": "../kanban-board.png",
      };
      const guides = [
        {
          path: "install",
          file: "DEPLOYMENT.md",
          title: "Self-host Kanbrix with Docker Compose & Kubernetes",
          description:
            "Install Kanbrix with Docker Compose, prebuilt GHCR images, Caddy HTTPS, or Helm in minutes.",
          priority: "0.9",
        },
        {
          path: "compare",
          file: "COMPARE.md",
          title: "Kanbrix vs Jira Cloud, Linear, Plane & Forgejo",
          description:
            "Side-by-side comparison of Kanbrix against Jira Cloud, Linear, Plane, and Forgejo for self-hosted engineering teams.",
          priority: "0.9",
        },
        {
          path: "import-from-jira",
          file: "IMPORT-FROM-JIRA.md",
          title: "Import Jira, GitHub, Linear & Forgejo issues into Kanbrix",
          description:
            "Preview external tickets, map workflow statuses, and migrate projects to Kanbrix with zero lock-in.",
          priority: "0.8",
        },
        {
          path: "github",
          file: "GITHUB.md",
          title: "Link GitHub branches and pull requests to Kanbrix issues",
          description:
            "Connect GitHub with an access token or a webhook and see the branches, pull requests and builds of every Kanbrix issue.",
          priority: "0.8",
        },
        {
          path: "mcp",
          file: "MCP.md",
          title: "Connect ChatGPT, Claude, Cursor & Copilot via MCP",
          description:
            "Use Kanbrix's built-in Model Context Protocol (MCP) server over stdio or remote HTTPS OAuth 2.1.",
          priority: "0.8",
        },
        {
          path: "keycloak-sso",
          file: "KEYCLOAK.md",
          title: "Keycloak OIDC SSO & Role Sync for Kanbrix",
          description:
            "Run Kanbrix with Keycloak OIDC single sign-on, Single Logout, and automatic workspace role synchronization.",
          priority: "0.7",
        },
        {
          path: "architecture",
          file: "ARCHITECTURE.md",
          title: "Kanbrix Architecture (Rust Axum, PostgreSQL, React)",
          description:
            "Technical overview of Kanbrix's high-performance Rust backend, PostgreSQL schema, Redis cache, and WebSocket sync.",
          priority: "0.7",
        },
      ];

      llmsLines.push("", "## Guides");
      for (const guide of guides) {
        const url = new URL(`${guide.path}/`, canonical).href;
        const markdown = await readFile(new URL(`../../../docs/${guide.file}`, import.meta.url), "utf8");
        const content = renderToStaticMarkup(createElement("main", {
          className: "mx-auto max-w-3xl px-5 py-10",
        },
        createElement("nav", { "aria-label": "Breadcrumb", className: "mb-8 flex items-center gap-2 text-sm text-muted-foreground" },
          createElement("a", { href: base, className: "underline hover:text-foreground" }, "Kanbrix Home"),
          createElement("span", { "aria-hidden": "true" }, "/"),
          createElement("span", null, guide.title),
        ),
        createElement("article", { className: "prose max-w-none dark:prose-invert" },
          createElement(ReactMarkdown, {
            urlTransform: (u) => guideLinks[u] ?? defaultUrlTransform(u),
          }, markdown),
        )));
        const breadcrumbLd = serializeLd({
          "@context": "https://schema.org",
          "@type": "BreadcrumbList",
          itemListElement: [
            { "@type": "ListItem", position: 1, name: "Kanbrix", item: canonical.href },
            { "@type": "ListItem", position: 2, name: guide.title, item: url },
          ],
        });
        const articleLd = serializeLd({
          "@context": "https://schema.org",
          "@type": "TechArticle",
          headline: guide.title,
          description: guide.description,
          url,
          image,
          dateModified: today,
          author: { "@type": "Organization", name: "Kanbrix" },
        });
        const html = shell
          .replace(/<script type="module"[^>]*><\/script>/g, "")
          .replace(/<link rel="modulepreload"[^>]*>/g, "")
          .replace('<div id="root"></div>', () => content)
          .replace(/<title>[^<]*<\/title>/, `<title>${guide.title} | Kanbrix</title>`)
          .replace(/(<meta (?:name|property)="(?:og:title|twitter:title)" content=")[^"]*"/g, `$1${guide.title} | Kanbrix"`)
          .replace(/(<meta (?:name|property)="(?:description|og:description|twitter:description)" content=")[^"]*"/g, `$1${guide.description}"`)
          .replace(
            "</head>",
            `<link rel="canonical" href="${url}">\n<meta property="og:url" content="${url}">\n<meta property="og:image" content="${image}">\n<meta name="twitter:image" content="${image}">\n<script type="application/ld+json">${breadcrumbLd}</script>\n<script type="application/ld+json">${articleLd}</script>\n</head>`,
          );
        await mkdir(`dist/${guide.path}`, { recursive: true });
        await writeFile(`dist/${guide.path}/index.html`, html);
        sitemapEntries.push({ loc: url, priority: guide.priority, changefreq: "weekly" });
        llmsLines.push(`- [${guide.title}](${url}): ${guide.description}`);
      }
    }
    await writeFile(
      "dist/sitemap.xml",
      `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${sitemapEntries
        .map(
          (e) =>
            `  <url><loc>${e.loc}</loc><lastmod>${today}</lastmod><changefreq>${e.changefreq}</changefreq><priority>${e.priority}</priority></url>`,
        )
        .join("\n")}\n</urlset>\n`,
    );
    robots += `Sitemap: ${new URL("sitemap.xml", canonical).href}\n`;
  }
  home = home.replace("</head>", () => `${headTags.join("\n")}\n</head>`);
  await writeFile("dist/robots.txt", robots);
  await writeFile("dist/llms.txt", `${llmsLines.join("\n")}\n`);
  const appHtml = shell.includes('name="robots"')
    ? shell.replace(/<meta\s+name="robots"\s+content="[^"]*"\s*\/?>/i, '<meta name="robots" content="noindex, nofollow" />')
    : shell.replace("</head>", '<meta name="robots" content="noindex, nofollow" /></head>');
  if (!pages) await writeFile("dist/app.html", appHtml);
  await writeFile("dist/index.html", home);
} finally {
  await vite.close();
}
