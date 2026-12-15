import { invoke } from "@tauri-apps/api/core";
import { sameGrant, TeamAccessError, TeamRejectedError, validGrant } from "./team-client";
import type { EvidencePreview, Grant, Offer, TeamClient, TeamReply } from "./team-client";

type BrowserWorkspace = { origin: string; workspace: string; grant_id: string };

// None of these commands returns or uses an invitation code or device token.
export const desktopTeamBrowser = {
  known: () => invoke<BrowserWorkspace | null>("team_browser_workspace"),
  review: (origin: string) => invoke<string>("team_review_browser_origin", { origin }),
  open: (origin: string, grantId?: string) => invoke<void>("team_open_in_browser", { origin, grantId }),
};

async function native<T>(command: string, args?: Record<string, unknown>, invite = false): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (issue) {
    if (issue === "TEAM_DENIED") {
      if (invite) throw new Error("This invitation could not be verified. Check the code, expiry and workspace.");
      throw new TeamAccessError();
    }
    if (issue === "TEAM_REJECTED") throw new TeamRejectedError();
    // Reject arbitrary native error strings; none of them belong in the
    // rendered conversation, especially when an invitation was supplied.
    throw new Error("The shared workspace did not complete that request. Try again.");
  }
}

/** Per-window adapter. Native code holds the credential; this only retains
 * the in-memory scope required to address logout and protect stale replies. */
export function createDesktopTeamClient(): TeamClient {
  let latest: Grant | null = null;
  let revision = 0;
  function active(grant: Grant) {
    if (!latest || !sameGrant(latest, grant)) throw new TeamAccessError();
  }
  return {
    channel: "device",
    async session() {
      const current = ++revision;
      try {
        const grant = await native<Grant | null>("team_session");
        if (current !== revision) return latest;
        if (grant && !validGrant(grant, "device")) throw new Error("The native session did not match this device.");
        latest = grant;
        return grant;
      } catch (issue) {
        if (issue instanceof TeamAccessError) {
          if (current === revision) latest = null;
          return null;
        }
        throw issue;
      }
    },
    preview: (code, origin) => native<Offer>("team_preview", { origin, code }, true),
    async claim(code, origin, expected) {
      const current = ++revision;
      const grant = await native<Grant>("team_claim", { origin, code, expected }, true);
      if (current !== revision) throw new TeamAccessError();
      latest = grant;
      return grant;
    },
    async request(grant, action) {
      active(grant);
      try {
        const reply = await native<TeamReply>("team_request", { grant, action });
        active(grant);
        return reply;
      } catch (issue) {
        if (issue instanceof TeamAccessError && latest && sameGrant(latest, grant)) latest = null;
        throw issue;
      }
    },
    async logout(grant) {
      active(grant);
      ++revision;
      try {
        await native<null>("team_logout", { grant });
        if (latest && sameGrant(latest, grant)) latest = null;
      } catch (issue) {
        if (issue instanceof TeamAccessError && latest && sameGrant(latest, grant)) latest = null;
        throw issue;
      }
    },
    async saved() {
      const grant = await native<Grant | null>("team_saved");
      if (grant && !validGrant(grant, "device")) throw new Error("The saved connection did not match this device.");
      return grant;
    },
    async forget(grant) {
      ++revision;
      await native<null>("team_forget", { grant });
      if (latest && sameGrant(latest, grant)) latest = null;
    },
    async prepareEvidence(grant, key) {
      active(grant);
      const preview = await native<EvidencePreview>("team_prepare_evidence", { grant, key });
      active(grant);
      return preview;
    },
  };
}
