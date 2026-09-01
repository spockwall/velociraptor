// Segmented Polymarket / Kalshi switch shown on the Profile pages.
// Polymarket → the public-account explorer (/pm-explorer);
// Kalshi     → our own portfolio dashboard (/profile/kalshi).

import { useNavigate } from "react-router-dom";

const OPTIONS = [
    { id: "polymarket", label: "Polymarket", to: "/pm-explorer" },
    { id: "kalshi", label: "Kalshi", to: "/profile/kalshi" },
] as const;

export type ProfileExchange = (typeof OPTIONS)[number]["id"];

export default function ProfileToggle({ active }: { active: ProfileExchange }) {
    const navigate = useNavigate();
    return (
        <div className="flex items-center gap-1 p-0.5 rounded-md border border-border-strong bg-bg-surface w-fit">
            {OPTIONS.map((o) => (
                <button
                    key={o.id}
                    onClick={() => o.id !== active && navigate(o.to)}
                    className={`px-3 py-1 rounded text-[11px] font-medium transition-colors ${
                        active === o.id
                            ? "text-white bg-bg-hover"
                            : "text-text-muted hover:text-text-primary"
                    }`}
                >
                    {o.label}
                </button>
            ))}
        </div>
    );
}
