import { Suspense, lazy, useEffect, useLayoutEffect, useRef, useState } from "react";
import { DemoBoard, initial, stages, tasks, type BoardProps } from "./DemoBoard";
import { LandingBoardPreview } from "./LandingBoardPreview";
import type { ComponentType } from "react";
import { Link } from "react-router-dom";
import {
  ArrowDown, ArrowRight, Check, ChevronDown, ClipboardList, Columns3, Copy, Cpu, FileText,
  GitBranch, GitPullRequest, Package, RotateCcw, Server, Terminal,
} from "lucide-react";
import { api } from "../lib/api";
import { useDocumentMeta } from "../lib/useDocumentMeta";
import { copyTextToClipboard } from "../lib/utils";
import { version as featuredVersion } from "../../package.json";
import "./landing.css";

const stableVersion = "1.3.0";
const dockerQuickstart = `git clone https://github.com/toozuuu/kanbrix.git\ncd kanbrix\ndocker compose -f docker-compose.yml -f docker-compose.prebuilt.yml up -d --no-build --pull always --wait`;

export const LANDING_DESCRIPTION =
  "Self-host Kanbrix v1.3.0, a fast Rust + React open-source Jira alternative & software forge (AGPL-3.0) with Kanban/Scrum boards, project docs, native Git hosting, PRs with AI code review, CI/CD Actions, OCI/package registry, Keycloak SSO, SCIM 2.0, and MCP—running on as little as 1 vCPU and 1 GB RAM.";

export const LANDING_FEATURES = [
  {
    icon: GitPullRequest,
    title: "Native Git hosting, PRs & AI code review",
    body: "Host bare Git repositories right alongside your boards—with Smart HTTP push/pull, Pull Requests, and built-in CI/CD.",
    details: [
      "Browse branches, tags, line-numbered code, verified commit badges, and .tar.gz archives, protected by branch protection rules and OpenSSH keys.",
      "Review Pull Requests with unified diffs, inline comments, Merge/Squash/Rebase, automatic Closes KEY-123 issue closing, and one-click AI Code Review.",
      "Run self-hosted Kanbrix Actions CI runners with masked secrets, terminal logs, and AI failure triage—plus a built-in OCI (/v2/), npm, Cargo & generic registry.",
    ],
  },
  {
    icon: Terminal,
    title: "Built-in AI Bot, docs & MCP connector",
    body: "Write shareable project docs, run an AI Bot directly on tickets and PRs, and connect coding assistants via MCP.",
    details: [
      "Share project docs publicly (View, Comment, or Edit) with guest version history, highlight-to-comment, highlight-to-issue, and dark-mode Mermaid diagrams.",
      "Configure OpenAI, Grok (xAI), OpenRouter, or custom endpoints to break down issues, draft release notes, review PRs, triage CI failures, and reply to @bot.",
      "Connect ChatGPT, Claude, Cursor, Copilot, or Claude Code via OAuth 2.1 or stdio MCP, plus import from Jira, Forgejo/Gitea, GitHub, or Linear.",
    ],
    guide: {
      href: "https://github.com/toozuuu/kanbrix/blob/main/docs/MCP.md",
      label: "Set up the MCP connector",
    },
  },
  {
    icon: Columns3,
    title: "Multi-board, Roadmap & Releases",
    body: "Run multiple boards, milestones, downloadable SHA-256 release binary assets, Jira-style Releases, and a public customer Roadmap with feature voting.",
  },
  {
    icon: ClipboardList,
    title: "Portfolio, SLA & Recurring Tasks",
    body: "Track cross-project health, live SLA countdown badges, recurring scheduled issues, inbound email-to-ticket, JQL filters, and CSV/JSON audit export.",
  },
  {
    icon: Package,
    title: "OCI, npm, Cargo & Generic Registry",
    body: "Publish Docker/OCI container images (/v2/), npm packages, Cargo crates, PyPI, and generic binaries with SHA-256 digests and Local/S3 streaming.",
  },
  {
    icon: Server,
    title: "Keycloak SSO, SCIM 2.0 & ForgeFed",
    body: "Deploy with Docker Compose or Helm; connect Keycloak OIDC SSO, Okta/Entra SCIM 2.0 user provisioning, Org Teams, and ForgeFed federation.",
  },
];

const HARDWARE_TIERS = [
  {
    tier: "Starter / Solo",
    users: "1–15 users",
    recommended: false,
    cpu: "1 vCPU (amd64 or arm64)",
    ram: "1 GB RAM (prebuilt images)",
    storage: "10 GB SSD",
    summary:
      "Runs the Rust API, React/Nginx UI, PostgreSQL, and Redis on a $4–$6/mo VPS or Raspberry Pi 4/5 (~350–500 MB idle RAM).",
  },
  {
    tier: "Team / Production",
    users: "15–100 users",
    recommended: true,
    cpu: "2 vCPU",
    ram: "2–4 GB RAM",
    storage: "40 GB NVMe SSD",
    summary:
      "Sweet spot for Kanban/Scrum, Docs, Native Git Hosting, Pull Requests, Package Registry, and optional Keycloak SSO.",
  },
  {
    tier: "Organization / Forge+",
    users: "100+ users",
    recommended: false,
    cpu: "4+ vCPU",
    ram: "8 GB RAM",
    storage: "100 GB+ NVMe or S3/R2",
    summary:
      "Built for Kubernetes (Helm), SCIM 2.0, heavy Git/OCI traffic, offloaded S3 object storage, and dedicated CI runner workers.",
  },
];

export const LANDING_FAQS = [
  {
    question: "What hardware specs do I need to self-host Kanbrix?",
    answer:
      "With prebuilt multi-arch GHCR images (linux/amd64 and linux/arm64), Kanbrix runs comfortably on 1 vCPU, 1 GB RAM, and 10 GB SSD (idle footprint is under 512 MB RAM across Rust API, Nginx, PostgreSQL, and Redis). For 15–100 users with native Git hosting, packages, or Keycloak SSO, we recommend 2 vCPU, 2–4 GB RAM, and 40 GB SSD. Building from source requires 2+ vCPU and 4 GB RAM (or 2 GB RAM + 2 GB swap) for Rust and Vite compilation.",
  },
  {
    question: "Is Kanbrix a free, open-source Jira alternative for companies?",
    answer:
      "Yes. Kanbrix is licensed under the GNU Affero General Public License v3.0 (AGPL-3.0). Personal users and commercial companies can self-host Kanbrix for free on their own servers, Docker, or Kubernetes with zero per-seat fees.",
  },
  {
    question: "How does Kanbrix compare to Jira Cloud, Linear, Plane, and Forgejo?",
    answer:
      "Unlike Jira Cloud or Linear, Kanbrix runs on your own hardware in a single Rust binary + PostgreSQL with no per-seat billing. In v1.3.0, Kanbrix combines full Jira-style project management (multi-board Kanban/Scrum, Docs, SLA countdowns, Public Roadmaps) with a complete self-hosted forge: native Git hosting, Pull Requests with AI code review, self-hosted CI/CD Actions, an OCI/npm/Cargo package registry, ForgeFed federation, Keycloak SSO, SCIM 2.0, and an OAuth 2.1 MCP server.",
  },
  {
    question: "Can external users view, comment on, or edit shared docs without an account?",
    answer:
      "Yes. Toggle public sharing on any project doc and choose View only, Can comment, or Can edit. External users can highlight text to add section comments, and every external edit is saved to version history with their name so your team can review or restore earlier versions.",
  },
  {
    question: "Does Kanbrix support Keycloak SSO, SCIM 2.0, and built-in AI?",
    answer:
      "Yes. Run the included Keycloak Docker overlay for OIDC SSO with Single Logout and role sync, provision users from Okta/Entra/Keycloak via RFC 7644 SCIM 2.0, and connect OpenAI, Grok (xAI), OpenRouter, or custom endpoints for the built-in AI Bot (ticket assist, PR code review, and CI failure triage).",
  },
  {
    question: "Does Kanbrix support native Git hosting, Pull Requests, and CI/CD?",
    answer:
      "Yes. Create bare Git repositories per project, clone/push over Smart HTTP, manage OpenSSH keys and branch protection rules, open Pull Requests that auto-close linked issues on merge, and register self-hosted Kanbrix Actions runners alongside a built-in OCI/npm/Cargo/generic package registry.",
  },
  {
    question: "Which coding assistants can connect through MCP?",
    answer:
      "The built-in Model Context Protocol (MCP) connector works with ChatGPT, Claude, Cursor, GitHub Copilot Chat in VS Code, and Claude Code over local stdio or remote HTTPS with OAuth 2.1 (native, Auth0, or Keycloak).",
  },
  {
    question: "Can I try every feature without manually setting up data?",
    answer:
      "Yes. After signing in, click Load sample project to automatically seed a full showcase project with 10 enriched issues, 3 sprints, boards, SLA policies, public roadmap, Mermaid docs, milestones, releases with a binary asset, a live Git repo with branches and PR #1, CI runs, and OCI/npm/generic packages.",
  },
];

const ARCHITECTURE_SPECS = [
  { label: "Backend", value: "Rust + Axum single binary (~40 MB RAM)" },
  { label: "Storage", value: "PostgreSQL, Redis, Local or S3 + /app/repos" },
  { label: "Architectures", value: "linux/amd64 & linux/arm64 (GHCR / Helm)" },
  { label: "Minimum VPS", value: "1 vCPU · 1 GB RAM · 10 GB SSD" },
];

const HeroThreeScene = lazy(() =>
  import("./HeroThreeScene").then((module) => ({ default: module.HeroThreeScene })),
);

const useBoardLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;

export function LandingPage({ marketingOnly = false }: { marketingOnly?: boolean }) {
  useDocumentMeta({
    title: "Kanbrix | Open-Source Self-Hosted Jira Alternative",
    description: LANDING_DESCRIPTION,
  });
  const [positions, setPositions] = useState(initial);
  const [list, setList] = useState(false);
  const [notice, setNotice] = useState("");
  const [shareUrl, setShareUrl] = useState("");
  const [copiedCmd, setCopiedCmd] = useState(false);
  const [mounted, setMounted] = useState(false);
  const [heroPointer, setHeroPointer] = useState({ x: 0, y: 0 });
  useEffect(() => {
    setMounted(true);
    const saved = new URLSearchParams(window.location.search).get("demo");
    if (saved && /^[012]{3}$/.test(saved)) setPositions([...saved].map(Number));
  }, []);
  const demo = useRef<HTMLElement>(null);
  const previousCardPositions = useRef(new Map<string, DOMRect>());
  const focusedCard = useRef<string | undefined>(undefined);
  const [Board, setBoard] = useState<ComponentType<BoardProps>>(() => DemoBoard);
  // Unknown until the instance answers, so a closed instance never flashes a sign-up button.
  const [registrationOpen, setRegistrationOpen] = useState<boolean | null>(null);
  useEffect(() => {
    if (marketingOnly) return;
    let active = true;
    api.auth.oidcConfig()
      .then(config => { if (active) setRegistrationOpen(config.registration_enabled !== false); })
      .catch(() => { if (active) setRegistrationOpen(true); });
    return () => { active = false; };
  }, [marketingOnly]);
  useEffect(() => {
    let active = true;
    const load = () => { void import("./DraggableDemo").then(module => {
      if (active) setBoard(() => module.default);
    }).catch(() => {}); };
    if (!demo.current || !window.IntersectionObserver) { load(); return () => { active = false; }; }
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) { observer.disconnect(); load(); }
    }, { rootMargin: "150px" });
    observer.observe(demo.current);
    return () => { active = false; observer.disconnect(); };
  }, []);
  function captureBoard() {
    const cards = demo.current?.querySelectorAll<HTMLElement>("[data-demo-card]");
    const active = document.activeElement;
    focusedCard.current = active?.matches("[data-demo-action]")
      ? active.closest<HTMLElement>("[data-demo-card]")?.dataset.demoCard
      : undefined;
    previousCardPositions.current.clear();
    if (!window.matchMedia?.("(prefers-reduced-motion: no-preference)").matches) return;
    cards?.forEach(card => {
      const ticket = card.firstElementChild;
      if (card.dataset.demoCard && ticket) {
        previousCardPositions.current.set(card.dataset.demoCard, ticket.getBoundingClientRect());
      }
    });
  }

  useBoardLayoutEffect(() => {
    demo.current?.querySelectorAll<HTMLElement>("[data-demo-card]").forEach(card => {
      const key = card.dataset.demoCard;
      if (!key) return;
      if (focusedCard.current === key) {
        card.querySelector<HTMLElement>("[data-demo-action]")?.focus({ preventScroll: true });
      }
      const previous = previousCardPositions.current.get(key);
      if (!previous || typeof card.animate !== "function") return;
      card.getAnimations().forEach(animation => { animation.cancel(); });
      const next = card.getBoundingClientRect();
      const x = previous.left - next.left;
      const y = previous.top - next.top;
      if (Math.abs(x) < 1 && Math.abs(y) < 1) return;
      card.animate(
        [{ translate: `${x}px ${y}px` }, { translate: "0 0" }],
        { duration: 360, easing: "cubic-bezier(.2,.75,.25,1)" },
      );
    });
    previousCardPositions.current.clear();
    focusedCard.current = undefined;
  }, [positions, list]);

  function move(index: number, next = (positions[index] + 1) % stages.length) {
    if (positions[index] === next) return;
    captureBoard();
    setPositions(previous => previous.map((value, i) => i === index ? next : value));
    setNotice(`${tasks[index].title} moved to ${stages[next]}`);
    setShareUrl("");
  }
  function changeView(next: boolean) {
    if (list === next) return;
    captureBoard();
    setList(next);
  }
  async function share() {
    const url = new URL("/", window.location.origin);
    url.searchParams.set("demo", positions.join(""));
    url.hash = "demo";
    if (await copyTextToClipboard(url.href)) {
      setNotice("Board link copied.");
    } else {
      setShareUrl(url.href);
      setNotice("Select and copy your board link.");
    }
  }
  async function copyQuickstart() {
    if (await copyTextToClipboard(dockerQuickstart)) {
      setCopiedCmd(true);
      setTimeout(() => setCopiedCmd(false), 1800);
    }
  }

  const done = positions.filter(stage => stage === 2).length;
  const featuredCapabilities = LANDING_FEATURES.filter(f => Boolean(f.details));
  const coreCapabilities = LANDING_FEATURES.filter(f => !f.details);

  return (
    <div className="launch">
      <div className="launch-nav-wrap">
        <header className="launch-nav">
          <Link to="/" className="launch-brand">
            <img src={`${import.meta.env.BASE_URL}kanbrix.svg`} width="32" height="32" alt="Kanbrix logo" />
            <span>Kanbrix</span>
          </Link>
          <nav aria-label="Site">
            <a href="#demo">Live board</a>
            <a href="#features">Capabilities</a>
            <a href="#self-host">Self-host</a>
            <a href="#hardware">Hardware</a>
            <a href="#faq">FAQ</a>
            {marketingOnly ? (
              <a className="launch-nav-cta" href="https://github.com/toozuuu/kanbrix">
                GitHub <ArrowRight size={15} aria-hidden="true" />
              </a>
            ) : (
              <Link className="launch-nav-cta" to="/login">
                Sign in <ArrowRight size={15} aria-hidden="true" />
              </Link>
            )}
          </nav>
        </header>
      </div>

      <main>
        <section className="launch-hero">
          <div className="launch-copy">
            <div className="launch-release">
              <span className="launch-release-dot" aria-hidden="true" />
              <a href={`https://github.com/toozuuu/kanbrix/releases/tag/v${stableVersion}`}>
                Kanbrix v{stableVersion}
              </a>
              {featuredVersion !== stableVersion && (
                <span>Previewing v{featuredVersion}</span>
              )}
            </div>
            <h1>Issue tracking &amp; software forge on your hardware.</h1>
            <p>
              Plan sprints, track issues, write project docs, host Git repos with AI-reviewed PRs, run CI/CD Actions,
              and publish OCI packages in one fast Rust workspace—running on as little as 1 vCPU and 1 GB RAM.
            </p>
            <div className="launch-actions">
              {marketingOnly ? (
                <a className="launch-btn-primary" href={`${import.meta.env.BASE_URL}install/`}>
                  Install with Docker <ArrowRight size={16} aria-hidden="true" />
                </a>
              ) : registrationOpen === false ? (
                <Link className="launch-btn-primary" to="/login">
                  Sign in <ArrowRight size={16} aria-hidden="true" />
                </Link>
              ) : (
                <Link
                  className="launch-btn-primary"
                  to="/register"
                  style={registrationOpen === null ? { visibility: "hidden" } : undefined}
                >
                  Create an account <ArrowRight size={16} aria-hidden="true" />
                </Link>
              )}
              <a className="launch-btn-secondary" href="#demo">
                Try the live board <ArrowDown size={15} aria-hidden="true" />
              </a>
            </div>
            <section className="launch-proof" aria-label="Key capabilities">
              <span>Kanban, Scrum, Docs &amp; Releases</span>
              <span>Native Git, PRs, CI Actions &amp; OCI Registry</span>
              <span>Runs on 1 vCPU / 1 GB RAM · AGPL-3.0</span>
            </section>
          </div>

          <div
            className="release-preview"
            onPointerMove={(e) => {
              const rect = e.currentTarget.getBoundingClientRect();
              if (!rect.width || !rect.height) return;
              setHeroPointer({
                x: ((e.clientX - rect.left) / rect.width) * 2 - 1,
                y: ((e.clientY - rect.top) / rect.height) * 2 - 1,
              });
            }}
            onPointerLeave={() => setHeroPointer({ x: 0, y: 0 })}
          >
            {mounted && (
              <Suspense fallback={null}>
                <HeroThreeScene stage={positions[0]} pointer={heroPointer} />
              </Suspense>
            )}
            <div className="release-preview-content">
              <div className="release-heading">
                <span><GitBranch size={16} aria-hidden="true" /> Release workflow</span>
                <span className="release-key">{tasks[0].key}</span>
              </div>
              <fieldset className="release-track" aria-label="Release workflow stages">
                <div className="release-track-line"><i style={{ width: `${positions[0] * 50}%` }} /></div>
                {stages.map((stage, i) => (
                  <button
                    type="button"
                    key={stage}
                    className="release-stop"
                    data-reached={i <= positions[0]}
                    aria-pressed={i === positions[0]}
                    onClick={() => move(0, i)}
                  >
                    <span aria-hidden="true">
                      {i < positions[0] || (i === 2 && positions[0] === 2) ? <Check size={13} /> : <i />}
                    </span>
                    {stage}
                  </button>
                ))}
              </fieldset>
              <div className="release-ticket">
                <div className="release-ticket-body" key={positions[0]}>
                  <span className="release-state">{stages[positions[0]]}</span>
                  <h2>{tasks[0].title}</h2>
                </div>
                <button
                  type="button"
                  onClick={() => move(0)}
                  aria-label={`${tasks[0].title}: ${["start work", "complete work", "reopen issue"][positions[0]]}`}
                >
                  {["Start work", "Mark done", "Reopen issue"][positions[0]]}
                  {positions[0] === 2 ? <RotateCcw size={15} aria-hidden="true" /> : <ArrowRight size={15} aria-hidden="true" />}
                </button>
              </div>
            </div>
          </div>
        </section>

        <LandingBoardPreview
          demoRef={demo}
          Board={Board}
          positions={positions}
          list={list}
          done={done}
          notice={notice}
          shareUrl={shareUrl}
          onChangeView={changeView}
          onMove={move}
          onShare={share}
        />

        <section id="features" className="launch-section" aria-labelledby="features-heading">
          <div className="launch-section-head">
            <h2 id="features-heading">Project planning and development tools</h2>
            <p>Everything your engineering team needs in one coherent workspace—without per-seat bloat.</p>
          </div>

          <div className="launch-spotlights">
            {featuredCapabilities.map(({ icon: Icon, ...feature }) => (
              <article key={feature.title} className="launch-spotlight">
                <div className="launch-spotlight-icon" aria-hidden="true">
                  <Icon size={20} />
                </div>
                <h3>{feature.title}</h3>
                <p>{feature.body}</p>
                {feature.details && (
                  <ul>
                    {feature.details.map(detail => <li key={detail}>{detail}</li>)}
                  </ul>
                )}
                {feature.guide && (
                  <a className="launch-feature-link" href={feature.guide.href}>
                    {feature.guide.label}
                    <ArrowRight size={15} aria-hidden="true" />
                  </a>
                )}
              </article>
            ))}
          </div>

          <div className="launch-specs-grid">
            {coreCapabilities.map(({ icon: Icon, ...feature }) => (
              <article key={feature.title} className="launch-spec-item">
                <h3>
                  <Icon size={18} aria-hidden="true" />
                  <span>{feature.title}</span>
                </h3>
                <p>{feature.body}</p>
              </article>
            ))}
          </div>
        </section>

        <section id="self-host" className="launch-section" aria-labelledby="self-host-heading">
          <div className="launch-deploy">
            <div className="launch-deploy-copy">
              <h2 id="self-host-heading">Up and running in 15 seconds.</h2>
              <p>
                Pull the prebuilt multi-arch GHCR images (or deploy via Helm / 1-click Render Blueprint),
                open port 5173, and click <strong>Load sample project</strong> to explore the full Forge+ workspace.
              </p>
              <dl className="launch-arch-list">
                {ARCHITECTURE_SPECS.map(spec => (
                  <div key={spec.label}>
                    <dt>{spec.label}</dt>
                    <dd>{spec.value}</dd>
                  </div>
                ))}
              </dl>
            </div>
            <div className="launch-terminal">
              <div className="launch-terminal-bar">
                <span>15s prebuilt quick start</span>
                <button type="button" onClick={() => void copyQuickstart()}>
                  {copiedCmd ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
                  <span>{copiedCmd ? "Copied" : "Copy"}</span>
                </button>
              </div>
              <pre><code>{dockerQuickstart}</code></pre>
            </div>
          </div>
        </section>

        <section id="hardware" className="launch-section" aria-labelledby="hardware-heading">
          <div className="launch-section-head">
            <h2 id="hardware-heading">Hardware &amp; server requirements</h2>
            <p>
              Because Kanbrix compiles to a single native Rust binary instead of a heavy JVM or Node runtime,
              your entire team can run on modest hardware—from a $5/mo VPS or Raspberry Pi up to Kubernetes.
            </p>
          </div>

          <div className="launch-hardware-grid">
            {HARDWARE_TIERS.map((item) => (
              <article
                key={item.tier}
                className="launch-hardware-card"
                data-recommended={item.recommended ? "true" : undefined}
              >
                <div className="launch-hardware-head">
                  <div>
                    <h3>{item.tier}</h3>
                    <span className="launch-hardware-users">{item.users}</span>
                  </div>
                  {item.recommended && <span className="launch-hardware-badge">Recommended</span>}
                </div>
                <dl className="launch-hardware-specs">
                  <div>
                    <dt>CPU</dt>
                    <dd>{item.cpu}</dd>
                  </div>
                  <div>
                    <dt>Memory</dt>
                    <dd>{item.ram}</dd>
                  </div>
                  <div>
                    <dt>Storage</dt>
                    <dd>{item.storage}</dd>
                  </div>
                </dl>
                <p>{item.summary}</p>
              </article>
            ))}
          </div>

          <div className="launch-hardware-notes">
            <p>
              <Cpu size={16} aria-hidden="true" />
              <span>
                <strong>Prebuilt images vs. building from source:</strong> Pulling prebuilt{" "}
                <code>linux/amd64</code> or <code>linux/arm64</code> images from GHCR runs smoothly on 1 GB RAM.
                Building locally from source (<code>docker compose up --build</code>) needs <strong>2+ vCPU and 4 GB RAM</strong>{" "}
                (or 2 GB RAM + 2 GB swap) for Rust &amp; Vite compilation.
              </span>
            </p>
            <p>
              <FileText size={16} aria-hidden="true" />
              <span>
                <strong>Optional workloads:</strong> Enabling the bundled <strong>Keycloak SSO</strong> overlay adds
                ~512 MB–1 GB RAM. For <strong>Kanbrix Actions CI/CD</strong>, run self-hosted runners on separate
                worker VMs sized for your build pipelines.
              </span>
            </p>
          </div>
        </section>

        <section id="faq" className="launch-section launch-faq-layout" aria-labelledby="faq-heading">
          <div className="launch-faq-intro">
            <h2 id="faq-heading">Frequently asked questions</h2>
            <p>Practical answers on hosting, workflows, mentions, and connecting coding agents.</p>
          </div>
          <div className="launch-faq">
            {LANDING_FAQS.map((item) => (
              <details key={item.question} className="launch-faq-item">
                <summary>
                  <span>{item.question}</span>
                  <ChevronDown size={18} aria-hidden="true" />
                </summary>
                <p>{item.answer}</p>
              </details>
            ))}
          </div>
        </section>
      </main>

      <footer className="launch-footer">
        <div className="launch-footer-inner">
          <div className="launch-footer-brand">
            <img src={`${import.meta.env.BASE_URL}kanbrix.svg`} width="24" height="24" alt="" />
            <span>Kanbrix v{stableVersion}</span>
          </div>
          <div className="launch-footer-links">
            <a href="https://github.com/toozuuu/kanbrix" target="_blank" rel="noopener noreferrer">
              Kanbrix source code on GitHub
            </a>
            <a href="https://buymeacoffee.com/toozuuu" target="_blank" rel="noopener noreferrer">
              Buy Me a Coffee
            </a>
            {marketingOnly && (
              <>
                <a href={`${import.meta.env.BASE_URL}compare/`}>Kanbrix vs Jira &amp; Linear</a>
                <a href={`${import.meta.env.BASE_URL}install/`}>Install with Docker</a>
                <a href={`${import.meta.env.BASE_URL}import-from-jira/`}>Import from Jira</a>
                <a href={`${import.meta.env.BASE_URL}mcp/`}>MCP for AI Agents</a>
                <a href={`${import.meta.env.BASE_URL}keycloak-sso/`}>Keycloak SSO</a>
              </>
            )}
          </div>
        </div>
      </footer>
    </div>
  );
}
