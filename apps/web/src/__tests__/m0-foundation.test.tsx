import React from "react";
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DomainCommand, LumiTransport, WorkspaceSnapshot } from "@lumi/contracts";
import { sanitizeArticleHtml, sliceCoordinateSentences } from "../lib/sanitize";
import { useUiStore } from "../store/ui-store";
import { App } from "../App";

afterEach(() => {
  cleanup();
});

describe("DOMPurify & coordinate utilities", () => {
  it("strips script/iframe/javascript URLs and adds safe rel on external links", () => {
    const dirty = `<p onclick="alert(1)">Hello <a href="https://example.com">link</a> <a href="javascript:evil()">bad</a></p><script>evil()</script><iframe src="https://evil.com"></iframe>`;
    const clean = sanitizeArticleHtml(dirty);
    expect(clean).not.toContain("<script");
    expect(clean).not.toContain("<iframe");
    expect(clean).not.toContain("onclick");
    expect(clean).not.toContain("javascript:");
    expect(clean).toContain('rel="noopener noreferrer"');
  });

  it("slices plain text using sentence coordinate offsets", () => {
    const text = "第一句内容。第二句测试！";
    const slices = sliceCoordinateSentences(text, [0, 6]);
    expect(slices).toEqual(["第一句内容。", "第二句测试！"]);
  });
});

describe("3-pane workspace shell & honest set-semantics", () => {
  it("does NOT auto-mark read on open, and commits explicit set_document_state on click", async () => {
    useUiStore.setState({
      filter: "all",
      selectedSubscriptionId: null,
      selectedDocId: null,
      sentenceFocusMode: false,
      activeSentenceIndex: 0,
      theme: "stone-light",
      einkMode: false,
    });

    const committed: DomainCommand[][] = [];
    const mockSnapshot: WorkspaceSnapshot = {
      head_seq: 3,
      sources: [
        {
          id: "src_1",
          kind: "rss",
          title: "Test Feed",
          site_url: null,
          feed_url: "https://example.com/rss.xml",
          etag: null,
          last_modified: null,
          backoff_until: null,
          fetch_status: null,
          created_at: 1,
          updated_at: 1,
        },
      ],
      subscriptions: [
        {
          id: "sub_1",
          source_id: "src_1",
          folder: "Tech",
          title_override: null,
          view_mode: "article",
          is_muted: false,
          is_paused: false,
          sort_order: 0,
          created_at: 1,
          updated_at: 1,
        },
      ],
      documents: [
        {
          id: "doc_1",
          source_id: "src_1",
          kind: "stream_item",
          canonical_url: "https://example.com/post-1",
          title: "Architecture Invariant Check",
          author: "Zephyr",
          summary: "Testing set semantics",
          content_html: "<p>First sentence. Second sentence.</p>",
          plain_text: "First sentence. Second sentence.",
          has_extracted_content: false,
          published_at: 100,
          created_at: 100,
          state: {
            document_id: "doc_1",
            is_read: false,
            is_starred: false,
            read_later_at: null,
            progress_observed_at: null,
            cursor: null,
          },
          coordinates: {
            chapter_index: 0,
            block_offsets: [0],
            sentence_offsets: [0, 16],
          },
        },
      ],
      annotations: [],
    };

    const transport: LumiTransport = {
      kind: "tauri",
      bootstrap: vi.fn().mockResolvedValue({
        version: "3.0.0-alpha.0",
        protocol_version: 1,
        habitat: "desktop_local",
        needs_setup: false,
        allow_public_registration: false,
        current_user: { id: "local", username: "Local", role: "admin", created_at: 0 },
      }),
      setupInitialAdmin: vi.fn(),
      login: vi.fn(),
      activateInvite: vi.fn(),
      registerPublic: vi.fn(),
      logout: vi.fn(),
      getWorkspace: vi.fn().mockResolvedValue(mockSnapshot),
      commitEvents: vi.fn().mockImplementation(async (cmds: DomainCommand[]) => {
        committed.push(cmds);
        return { head_seq: 4, applied_events: [] };
      }),
      subscribeSource: vi.fn(),
      refreshSources: vi.fn(),
      extractDocument: vi.fn(),
      importOpml: vi.fn(),
      exportOpml: vi.fn(),
      getSyncStatus: vi.fn().mockResolvedValue({
        enabled: false,
        state: "disabled",
        server_url: null,
        remote_user_id: null,
        remote_username: null,
        last_pulled_remote_seq: 0,
        last_pushed_local_seq: 0,
        remote_head_seq: null,
        last_synced_at: null,
        backoff_until: null,
        last_error: null,
      }),
      configureSync: vi.fn(),
      triggerSync: vi.fn(),
      search: vi.fn().mockResolvedValue([]),
      rebuildProjections: vi.fn(),
      listUsers: vi.fn().mockResolvedValue([]),
      listInvites: vi.fn().mockResolvedValue([]),
      createInvite: vi.fn(),
      setRegistrationPolicy: vi.fn(),
    };

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={qc}>
        <App transport={transport} />
      </QueryClientProvider>,
    );

    await waitFor(() => {
      expect(screen.getAllByText("Architecture Invariant Check").length).toBeGreaterThan(0);
    });

    // Opening / selecting the article must NOT trigger commitEvents
    expect(committed).toHaveLength(0);

    // Explicit click on "标为已读" sends set_document_state with is_read: true
    fireEvent.click(screen.getByText("标为已读"));
    await waitFor(() => {
      expect(committed).toHaveLength(1);
    });
    expect(committed[0]?.[0]).toMatchObject({
      op: "set_document_state",
      document_id: "doc_1",
      is_read: true,
    });
  });
});
