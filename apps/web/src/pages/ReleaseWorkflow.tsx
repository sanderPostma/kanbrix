import { ArrowRight, Check, FileText, GitBranch, RotateCcw } from "lucide-react";
import { stages, tasks } from "./DemoBoard";

const action = ["Start work", "Mark done", "Reopen issue"];
const ticket = tasks[0];
const stars = Array.from({ length: 64 }, (_, i) => ({
  cx: (i * 197 + i * i * 7) % 600,
  cy: (i * 43 + 17) % 164,
  r: i % 5 ? 0.8 : 1.6,
  opacity: 0.25 + (i % 4) * 0.14,
}));

export function ReleaseWorkflow({ stage, onMove }: { stage: number; onMove: (next: number) => void }) {
  return (
    <div className="release-preview" data-stage={stage}>
      <div className="release-heading">
        <GitBranch size={17} aria-hidden="true" /> Release workflow
        <span>Step {stage + 1} of 3</span>
      </div>
      <fieldset className="release-track" aria-label="Release workflow stages">
        <div className="release-sky" aria-hidden="true">
          <svg aria-hidden="true" viewBox="0 0 600 180" preserveAspectRatio="none">
            {stars.map(star => <circle key={star.cy} {...star} fill="white" />)}
            <path fill="#285398" d="M0 125 67 91 153 145 242 110 317 142 424 103 470 119 556 84 600 107V180H0Z" />
            <path fill="#1a3971" d="M0 117 58 141 98 125 200 160 299 125 399 148 522 102 600 138V180H0Z" />
            <path fill="#0c1c38" d="M0 139 90 164 160 147 232 158 374 138 445 158 533 132 600 144V180H0Z" />
            <path className="release-route" d="M100 117 Q300 17 500 45" />
            <path className="release-route release-trail" pathLength="100" d="M100 117 Q300 17 500 45" />
          </svg>
          <div className="release-craft">
            <svg aria-hidden="true" viewBox="0 0 80 80" fill="none">
              <g transform="rotate(58 40 40)">
                <path className="release-flame" fill="#ffb454" d="M32 58Q30 68 40 80Q50 68 48 58Z" />
                <path fill="#fff3ba" d="M36 58 40 72 44 58Z" />
                <path fill="#619aff" d="M29 36Q13 42 17 65L32 54H48L63 65Q67 42 51 36Z"/>
                <path fill="#f3f9ff" d="M40 1Q18 20 30 55H50Q62 20 40 1Z"/>
                <path fill="#bdd8ff" d="M40 1Q51 22 42 55H50Q62 20 40 1Z"/>
                <path fill="#5091ff" d="M40 1Q33 7 30 16H50Q47 7 40 1Z"/>
                <circle cx="40" cy="31" r="8" fill="#102950" stroke="#88baff" strokeWidth="3" />
                <path d="M37 30Q38 27 41 27" stroke="white" strokeWidth="2" strokeLinecap="round" />
                <rect x="29" y="54" width="22" height="5" rx="2" fill="#5896ff"/>
              </g>
            </svg>
            {stage === 2 && <span className="release-burst" />}
          </div>
        </div>
        {stages.map((label, i) => (
          <button type="button" className="release-stop" key={label} aria-pressed={i === stage}
            data-reached={i <= stage} onClick={() => onMove(i)}>
            <span aria-hidden="true">{(i < stage || (i === 2 && stage === 2)) && <Check size={14} />}</span>
            <strong>{label}</strong>
          </button>
        ))}
      </fieldset>
      <div className="release-ticket">
        <div aria-live="polite" aria-atomic="true">
          <div className="release-meta">
            <FileText size={15} aria-hidden="true" /> {ticket.key}
            <span key={stage}>{stages[stage]}</span>
          </div>
          <h2>{ticket.title}</h2>
        </div>
        <button type="button" onClick={() => onMove((stage + 1) % stages.length)}
          aria-label={`${ticket.title}: ${["start work", "complete work", "reopen issue"][stage]}`}>
          {action[stage]}
          {stage === 2 ? <RotateCcw size={16} aria-hidden="true" /> : <ArrowRight size={16} aria-hidden="true" />}
        </button>
      </div>
    </div>
  );
}
