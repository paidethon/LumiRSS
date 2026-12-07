import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ApplyFilterRulesResponse,
  DocumentStreamPage,
  DocumentStreamQuery,
  DocumentView,
  FilterRule,
  PreviewCaptureRequest,
  PreviewCaptureResponse,
  SiteCaptureRule,
  SiteCatalogEntry,
  SiteDiscoverRequest,
  SiteDiscoverResponse,
  Source,
  SubscribeCaptureRequest,
  SubscribeSourceResponse,
  Subscription,
} from "@lumi/contracts";
import {
  CleanMediaPlayerBar,
  GalleryLightboxModal,
  GalleryMasonryGrid,
  StoryClusterDrawer,
  ThreadedForumTree,
  buildForumThreadTree,
  isSafeMediaHttpUrl,
  type ForumThreadItem,
  type ForumThreadNode,
  type GalleryCardItem,
  type GalleryLightboxImage,
  type MediaAttachmentLike,
} from "@lumi/ui";
import { sanitizeArticleHtml } from "../lib/sanitize";
import { HttpTransport, TransportError } from "../transport/http";

/** Mirrors the unexported `FORUM_MAX_DEPTH` in `@lumi/ui` multi-modal primitives. */
const FORUM_MAX_DEPTH = 16;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function forumItem(
  id: string,
  threadParentId: string | null,
  overrides: Partial<Pick<ForumThreadItem, "author" | "title" | "summary" | "published_at">> = {},
): ForumThreadItem {
  return {
    id,
    thread_parent_id: threadParentId,
    author: overrides.author ?? "Ada",
    published_at: overrides.published_at ?? 1_700_000_000,
    title: overrides.title ?? `Title ${id}`,
    summary: overrides.summary ?? `Summary ${id}`,
  };
}

function childAt(node: ForumThreadNode, index: number): ForumThreadNode {
  const child = node.children[index];
  if (!child) {
    throw new Error(`missing child ${index} under ${node.item.id}`);
  }
  return child;
}

function collectIds(nodes: readonly ForumThreadNode[]): string[] {
  const ids: string[] = [];
  const visit = (node: ForumThreadNode): void => {
    ids.push(node.item.id);
    for (const child of node.children) {
      visit(child);
    }
  };
  for (const node of nodes) {
    visit(node);
  }
  return ids;
}

function requireRoot(nodes: readonly ForumThreadNode[]): ForumThreadNode {
  const root = nodes[0];
  if (!root) {
    throw new Error("expected a forum root");
  }
  return root;
}

function walk(node: ForumThreadNode, depth: number): ForumThreadNode {
  let current = node;
  for (let step = 0; step < depth; step += 1) {
    current = childAt(current, 0);
  }
  return current;
}

function galleryCard(
  overrides: Partial<GalleryCardItem> & Pick<GalleryCardItem, "id" | "title" | "image_urls">,
): GalleryCardItem {
  const card: GalleryCardItem = {
    source_title: "Photos",
    is_read: false,
    caption: null,
    ...overrides,
    image_urls: [...overrides.image_urls],
  };
  Object.freeze(card.image_urls);
  Object.freeze(card);
  return card;
}

function mediaAttachment(
  overrides: Partial<MediaAttachmentLike> & Pick<MediaAttachmentLike, "url" | "kind">,
): MediaAttachmentLike {
  return {
    mime_type: null,
    title: null,
    duration_secs: null,
    byte_length: null,
    width: null,
    height: null,
    thumbnail_url: null,
    ...overrides,
  };
}

function mediaElement(container: HTMLElement, tag: "audio" | "video"): HTMLMediaElement {
  const element = container.querySelector(tag);
  if (!(element instanceof HTMLMediaElement)) {
    throw new Error(`expected a ${tag} element`);
  }
  return element;
}

function installMediaClock(element: HTMLMediaElement, currentSec: number, durationSec: number): void {
  let current = currentSec;
  Object.defineProperty(element, "currentTime", {
    configurable: true,
    get: () => current,
    set: (value: number) => {
      current = value;
    },
  });
  Object.defineProperty(element, "duration", {
    configurable: true,
    get: () => durationSec,
  });
}

function assertNoReadPayload(calls: ReadonlyArray<readonly unknown[]>): void {
  for (const args of calls) {
    const position = args[0];
    const duration = args[1];
    expect(args).toHaveLength(2);
    expect(typeof position).toBe("number");
    expect(typeof duration).toBe("number");
  }
}

function installFetchMock() {
  return vi.spyOn(globalThis, "fetch");
}

function jsonResponse(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: () => Promise.resolve(body),
  } as Response;
}

function readFetch(fetchMock: ReturnType<typeof installFetchMock>): { url: string; init: RequestInit } {
  expect(fetchMock).toHaveBeenCalledTimes(1);
  const call = fetchMock.mock.calls[0];
  if (!call) {
    throw new Error("fetch was not called");
  }
  const input = call[0];
  if (typeof input !== "string") {
    throw new Error("expected fetch to be called with a string URL");
  }
  const init = call[1];
  if (!init) {
    throw new Error("expected fetch init");
  }
  return { url: input, init };
}

function expectEndpoint(
  fetchMock: ReturnType<typeof installFetchMock>,
  url: string,
  method: "GET" | "POST",
  body?: unknown,
): void {
  const seen = readFetch(fetchMock);
  expect(seen.url).toBe(url);
  expect(seen.init.method ?? "GET").toBe(method);
  expect(seen.init.credentials).toBe("same-origin");
  expect(seen.init.headers).toMatchObject({ "Content-Type": "application/json" });
  if (body === undefined) {
    expect(seen.init.body).toBeUndefined();
  } else {
    expect(seen.init.body).toBe(JSON.stringify(body));
  }
}

const REJECTED_MEDIA_URLS: ReadonlyArray<readonly [string, string | null | undefined]> = [
  ["empty", ""],
  ["whitespace", "   "],
  ["null", null],
  ["undefined", undefined],
  ["javascript", "javascript:alert(1)"],
  ["javascript mixed case", "JaVaScRiPt:alert(1)"],
  ["vbscript", "vbscript:evil"],
  ["svg data url", "data:image/svg+xml;utf8,<svg onload=alert(1)>"],
  ["png data url", "data:image/png;base64,AAAA"],
  ["file", "file:///etc/passwd"],
  ["blob", "blob:https://example.com/123"],
  ["credentialed", "https://user:pass@cdn.example.com/img.jpg"],
];

const PRIVATE_MEDIA_URLS = [
  "http://localhost/a.jpg",
  "http://LOCALHOST/a.jpg",
  "http://sub.local/a.jpg",
  "http://svc.internal/a.jpg",
  "http://127.0.0.1/a.jpg",
  "http://0.0.0.0/a.jpg",
  "http://10.0.0.1/a.jpg",
  "http://100.64.0.1/a.jpg",
  "http://169.254.169.254/a.jpg",
  "http://172.16.5.4/a.jpg",
  "http://192.168.1.1/a.jpg",
  "http://[::1]/a.jpg",
  "http://[fd00::1]/a.jpg",
  "http://[fe80::1]/a.jpg",
] as const;

const PUBLIC_MEDIA_URLS = [
  "https://cdn.example.com/photo.webp",
  "http://media.example.org/podcast.mp3",
] as const;

describe("isSafeMediaHttpUrl", () => {
  it.each(REJECTED_MEDIA_URLS)("rejects %s URLs", (_label, value) => {
    expect(isSafeMediaHttpUrl(value)).toBe(false);
    expect(isSafeMediaHttpUrl(value, { blockPrivateIpLiterals: true })).toBe(false);
  });

  it.each(PRIVATE_MEDIA_URLS)(
    "blocks %s only when private literals are blocked",
    (url) => {
      expect(isSafeMediaHttpUrl(url)).toBe(true);
      expect(isSafeMediaHttpUrl(url, { blockPrivateIpLiterals: false })).toBe(true);
      expect(isSafeMediaHttpUrl(url, { blockPrivateIpLiterals: true })).toBe(false);
    },
  );

  it("permits clean public http(s) media URLs with or without the private-literal block", () => {
    for (const url of PUBLIC_MEDIA_URLS) {
      expect(isSafeMediaHttpUrl(url)).toBe(true);
      expect(isSafeMediaHttpUrl(url, { blockPrivateIpLiterals: false })).toBe(true);
      expect(isSafeMediaHttpUrl(url, { blockPrivateIpLiterals: true })).toBe(true);
    }
  });
});

describe("GalleryMasonryGrid and GalleryLightboxModal", () => {
  it("renders safe lazy images, drops unsafe URLs, and opens cards without marking them read", () => {
    const safe = galleryCard({
      id: "harbor",
      title: "Harbor",
      source_title: "Photos",
      is_read: false,
      image_urls: [
        "https://cdn.example.com/harbor.webp",
        "javascript:alert(1)",
        "https://user:pass@cdn.example.com/secret.jpg",
      ],
    });
    const blocked = galleryCard({
      id: "blocked",
      title: "Blocked shot",
      is_read: false,
      image_urls: ["javascript:alert(1)", "https://user:pass@cdn.example.com/secret.jpg"],
    });
    const onOpenLightbox = vi.fn();
    const onSelectItem = vi.fn();

    const { container } = render(
      <GalleryMasonryGrid items={[safe, blocked]} onOpenLightbox={onOpenLightbox} onSelectItem={onSelectItem} />,
    );

    const images = [...container.querySelectorAll("img")];
    expect(images).toHaveLength(1);
    const cover = images[0];
    if (!cover) {
      throw new Error("expected a cover image");
    }
    expect(cover.getAttribute("src")).toBe("https://cdn.example.com/harbor.webp");
    expect(cover).toHaveAttribute("referrerpolicy", "no-referrer");
    expect(cover).toHaveAttribute("loading", "lazy");
    expect(screen.getByText("+2 图")).toBeInTheDocument();
    expect(screen.getByText("无预览图")).toBeInTheDocument();
    expect(container.innerHTML).not.toContain("javascript:");
    expect(container.innerHTML).not.toContain("user:pass");

    fireEvent.click(screen.getByRole("button", { name: /Harbor/ }));
    expect(onOpenLightbox).toHaveBeenCalledTimes(1);
    expect(onOpenLightbox).toHaveBeenCalledWith(safe);
    expect(safe.is_read).toBe(false);

    const harborCard = container.querySelector("article");
    if (!(harborCard instanceof HTMLElement)) {
      throw new Error("expected the harbor card");
    }
    fireEvent.click(within(harborCard).getByRole("button", { name: "在列表中选中（不标记已读）" }));
    expect(onSelectItem).toHaveBeenCalledTimes(1);
    expect(onSelectItem).toHaveBeenCalledWith(safe);
    expect(safe.is_read).toBe(false);
    expect(blocked.is_read).toBe(false);
    expect(onOpenLightbox).toHaveBeenCalledTimes(1);
  });

  it("shows only safe images and moves between them with ArrowRight and ArrowLeft", async () => {
    const images: GalleryLightboxImage[] = [
      { url: "https://cdn.example.com/1.webp", caption: "One" },
      { url: "javascript:alert(1)", caption: "Bad script" },
      { url: "https://user:pass@cdn.example.com/2.jpg", caption: "Bad creds" },
      { url: "https://cdn.example.com/3.webp", caption: "Three" },
    ];
    const snapshot = images.map((image) => ({ ...image }));
    const onOpenChange = vi.fn();
    const onIndexChange = vi.fn();
    const onOpenInReader = vi.fn();

    const view = (index: number) => (
      <GalleryLightboxModal
        open
        onOpenChange={onOpenChange}
        images={images}
        index={index}
        onIndexChange={onIndexChange}
        onOpenInReader={onOpenInReader}
      />
    );

    const { rerender } = render(view(0));
    expect(await screen.findByText("图集预览")).toBeInTheDocument();
    const first = screen.getByRole("img", { name: "One" });
    expect(first).toHaveAttribute("src", "https://cdn.example.com/1.webp");
    expect(first).toHaveAttribute("referrerpolicy", "no-referrer");
    expect(screen.getByText("1 / 2")).toBeInTheDocument();
    expect(screen.queryByText("Bad script")).not.toBeInTheDocument();
    expect(screen.queryByText("Bad creds")).not.toBeInTheDocument();
    expect(document.body.innerHTML).not.toContain("javascript:");
    expect(document.body.innerHTML).not.toContain("user:pass");

    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(onIndexChange).toHaveBeenCalledTimes(1);
    expect(onIndexChange).toHaveBeenCalledWith(1);

    onIndexChange.mockClear();
    rerender(view(1));
    const second = await screen.findByRole("img", { name: "Three" });
    expect(second).toHaveAttribute("src", "https://cdn.example.com/3.webp");
    expect(second).toHaveAttribute("referrerpolicy", "no-referrer");
    expect(screen.getByText("2 / 2")).toBeInTheDocument();

    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(onIndexChange).toHaveBeenCalledWith(0);

    onIndexChange.mockClear();
    rerender(view(0));
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(onIndexChange).toHaveBeenCalledWith(1);

    onIndexChange.mockClear();
    fireEvent.click(screen.getByRole("button", { name: "在精读视图打开" }));
    expect(onOpenInReader).toHaveBeenCalledTimes(1);
    expect(onIndexChange).not.toHaveBeenCalled();
    expect(images).toEqual(snapshot);
  });

  it("does not change the image index from the keyboard while the lightbox is closed", () => {
    const onIndexChange = vi.fn();
    render(
      <GalleryLightboxModal
        open={false}
        onOpenChange={vi.fn()}
        images={[{ url: "https://cdn.example.com/1.webp", caption: "One" }]}
        index={0}
        onIndexChange={onIndexChange}
        onOpenInReader={vi.fn()}
      />,
    );

    fireEvent.keyDown(window, { key: "ArrowRight" });
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(onIndexChange).not.toHaveBeenCalled();
  });
});

describe("buildForumThreadTree and ThreadedForumTree", () => {
  it("nests replies by thread_parent_id without mutating the input", () => {
    const items = [
      forumItem("root", null, { title: "Root title", summary: "Root summary" }),
      forumItem("c1", "root", { title: "First child" }),
      forumItem("c2", "root", { title: "Second child" }),
      forumItem("c1a", "c1", { title: "Grandchild" }),
    ];
    const snapshot = structuredClone(items);
    const tree = buildForumThreadTree(items);

    expect(items).toEqual(snapshot);
    expect(tree).toHaveLength(1);
    const root = requireRoot(tree);
    expect(root.item).toBe(items[0]);
    expect(root.orphaned).toBe(false);
    expect(root.children.map((node) => node.item.id)).toEqual(["c1", "c2"]);
    expect(childAt(root, 0).orphaned).toBe(false);
    expect(childAt(childAt(root, 0), 0).item.id).toBe("c1a");
    expect(childAt(childAt(root, 0), 0).orphaned).toBe(false);
  });

  it("promotes missing-parent posts to orphaned roots and keeps their replies", () => {
    const tree = buildForumThreadTree([
      forumItem("root", null),
      forumItem("kid", "root"),
      forumItem("orphan", "missing-parent", { title: "Lost post" }),
      forumItem("orphan-reply", "orphan"),
    ]);

    expect(tree.map((node) => node.item.id)).toEqual(["root", "orphan"]);
    const root = requireRoot(tree);
    const orphan = tree[1];
    if (!orphan) {
      throw new Error("expected an orphan root");
    }
    expect(root.orphaned).toBe(false);
    expect(root.children.map((node) => node.item.id)).toEqual(["kid"]);
    expect(orphan.orphaned).toBe(true);
    expect(childAt(orphan, 0).item.id).toBe("orphan-reply");
    expect(childAt(orphan, 0).orphaned).toBe(false);
  });

  it("breaks a self-cycle without recursing", () => {
    expect(buildForumThreadTree([forumItem("a", "a")])).toEqual([]);
  });

  it("breaks a mutual cycle without recursing", () => {
    expect(buildForumThreadTree([forumItem("a", "b"), forumItem("b", "a")])).toEqual([]);
  });

  it("cuts an ancestor re-entry and marks the repeated node orphaned", () => {
    const rootItem = forumItem("a", null, { title: "Root A" });
    const childItem = forumItem("b", "a", { title: "Child B" });
    const cycleItem = forumItem("a", "b", { title: "Cycle A" });
    const tree = buildForumThreadTree([rootItem, childItem, cycleItem]);
    const root = requireRoot(tree);
    const child = childAt(root, 0);
    const cycle = childAt(child, 0);

    expect(root.item).toBe(rootItem);
    expect(root.orphaned).toBe(false);
    expect(child.item).toBe(childItem);
    expect(child.orphaned).toBe(false);
    expect(cycle.item).toBe(cycleItem);
    expect(cycle.orphaned).toBe(true);
    expect(cycle.children).toEqual([]);
  });

  it("caps deep nesting at FORUM_MAX_DEPTH and at an explicit maxDepth", () => {
    const deep: ForumThreadItem[] = [];
    for (let index = 0; index <= FORUM_MAX_DEPTH + 5; index += 1) {
      deep.push(forumItem(`n${index}`, index === 0 ? null : `n${index - 1}`));
    }
    const capped = buildForumThreadTree(deep);
    const cappedRoot = requireRoot(capped);
    const leaf = walk(cappedRoot, FORUM_MAX_DEPTH);
    const cappedIds = collectIds(capped);

    expect(capped).toHaveLength(1);
    expect(leaf.item.id).toBe(`n${FORUM_MAX_DEPTH}`);
    expect(leaf.children).toEqual([]);
    expect(cappedIds).toContain(`n${FORUM_MAX_DEPTH}`);
    expect(cappedIds).not.toContain(`n${FORUM_MAX_DEPTH + 1}`);

    const custom = buildForumThreadTree(
      [0, 1, 2, 3, 4].map((index) => forumItem(`n${index}`, index === 0 ? null : `n${index - 1}`)),
      2,
    );
    const customRoot = requireRoot(custom);
    expect(walk(customRoot, 2).item.id).toBe("n2");
    expect(walk(customRoot, 2).children).toEqual([]);
    expect(collectIds(custom)).toEqual(["n0", "n1", "n2"]);
  });

  it("renders author, title, and summary, and focuses the clicked reply", () => {
    const items = [
      forumItem("root", null, {
        author: "RootAuthor",
        title: "Root title",
        summary: "Root summary",
      }),
      forumItem("reply", "root", {
        author: "ReplyAuthor",
        title: "Reply title",
        summary: "Reply summary",
      }),
    ];
    const onFocusPost = vi.fn();
    render(<ThreadedForumTree nodes={buildForumThreadTree(items)} onFocusPost={onFocusPost} />);

    expect(screen.getByText("RootAuthor")).toBeInTheDocument();
    expect(screen.getByText("Root title")).toBeInTheDocument();
    expect(screen.getByText("Root summary")).toBeInTheDocument();
    expect(screen.getByText("ReplyAuthor")).toBeInTheDocument();
    expect(screen.getByText("Reply title")).toBeInTheDocument();
    expect(screen.getByText("Reply summary")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Reply title/ }));
    expect(onFocusPost).toHaveBeenCalledTimes(1);
    expect(onFocusPost).toHaveBeenCalledWith(
      expect.objectContaining({
        id: "reply",
        author: "ReplyAuthor",
        title: "Reply title",
        summary: "Reply summary",
      }),
    );
  });

  it("labels an orphaned reply thread", () => {
    render(
      <ThreadedForumTree
        nodes={buildForumThreadTree([
          forumItem("lost", "absent", { author: "Casey", title: "Lost post", summary: "Orphan summary" }),
        ])}
        onFocusPost={vi.fn()}
      />,
    );

    expect(screen.getByText("Casey")).toBeInTheDocument();
    expect(screen.getByText("Lost post")).toBeInTheDocument();
    expect(screen.getByText("Orphan summary")).toBeInTheDocument();
    expect(screen.getByText("回复串贴")).toBeInTheDocument();
  });
});

describe("CleanMediaPlayerBar and StoryClusterDrawer", () => {
  const episode = mediaAttachment({
    url: "https://cdn.example.com/episode.mp3",
    kind: "audio",
    mime_type: "audio/mpeg",
    title: "Episode",
  });

  it("renders a clean audio element, formats the initial position, and never autoplays", () => {
    const { container } = render(
      <CleanMediaPlayerBar
        attachment={episode}
        documentTitle="Night Drive"
        initialPositionMs={125_000}
        onSaveProgress={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const audio = mediaElement(container, "audio");
    expect(container.querySelector("video")).toBeNull();
    expect(audio.getAttribute("src")).toBe("https://cdn.example.com/episode.mp3");
    expect(audio).toHaveAttribute("preload", "none");
    expect(audio.hasAttribute("autoplay")).toBe(false);
    expect(audio.autoplay).toBe(false);
    expect(screen.getByText("Night Drive")).toBeInTheDocument();
    expect(screen.getByText("02:05 / 00:00")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "播放" })).toBeEnabled();
  });

  it("renders a clean video element with a safe poster and without autoplay", () => {
    const { container } = render(
      <CleanMediaPlayerBar
        attachment={mediaAttachment({
          url: "https://cdn.example.com/clip.mp4",
          kind: "video",
          mime_type: "video/mp4",
          thumbnail_url: "https://cdn.example.com/poster.jpg",
        })}
        onSaveProgress={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const video = mediaElement(container, "video");
    expect(container.querySelector("audio")).toBeNull();
    expect(video.getAttribute("src")).toBe("https://cdn.example.com/clip.mp4");
    expect(video.getAttribute("poster")).toBe("https://cdn.example.com/poster.jpg");
    expect(video).toHaveAttribute("preload", "none");
    expect(video.hasAttribute("autoplay")).toBe(false);
    expect(video.autoplay).toBe(false);
  });

  it("omits an unsafe poster while keeping the clean video source", () => {
    const { container } = render(
      <CleanMediaPlayerBar
        attachment={mediaAttachment({
          url: "https://cdn.example.com/clip.mp4",
          kind: "video",
          thumbnail_url: "javascript:alert(1)",
        })}
        onSaveProgress={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const video = mediaElement(container, "video");
    expect(video.getAttribute("src")).toBe("https://cdn.example.com/clip.mp4");
    expect(video.getAttribute("poster")).toBeNull();
    expect(container.innerHTML).not.toContain("javascript:");
  });

  it.each([
    ["javascript", "javascript:alert(1)", "audio"],
    ["vbscript", "vbscript:evil", "audio"],
    ["data", "data:audio/mpeg;base64,AAAA", "audio"],
    ["file", "file:///tmp/secret.mp3", "audio"],
    ["credentialed", "https://user:pass@cdn.example.com/ep.mp3", "audio"],
    ["hls loopback", "http://127.0.0.1/live.m3u8", "hls_stream"],
    ["hls metadata", "http://169.254.169.254/latest.m3u8", "hls_stream"],
  ] as const)("rejects a %s attachment instead of loading it", (_label, url, kind) => {
    const fetchMock = installFetchMock();
    const { container } = render(
      <CleanMediaPlayerBar
        attachment={mediaAttachment({ url, kind, title: "Blocked" })}
        onSaveProgress={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const tag = kind === "audio" ? "audio" : "video";
    const media = mediaElement(container, tag);
    expect(screen.getByText("媒体地址未通过安全校验。")).toBeInTheDocument();
    expect(media.getAttribute("src")).toBeNull();
    expect(media).toHaveAttribute("preload", "none");
    expect(media.hasAttribute("autoplay")).toBe(false);
    expect(screen.getByRole("button", { name: "播放" })).toBeDisabled();
    expect(container.innerHTML).not.toContain("javascript:");
    expect(container.innerHTML).not.toContain("vbscript:");
    expect(container.innerHTML).not.toContain("user:pass");
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("saves the changed playback position on pause and seek without a read-state payload", () => {
    const onSaveProgress = vi.fn();
    const { container } = render(
      <CleanMediaPlayerBar attachment={episode} onSaveProgress={onSaveProgress} onClose={vi.fn()} />,
    );
    const audio = mediaElement(container, "audio");
    installMediaClock(audio, 15, 80);

    fireEvent.pause(audio);
    expect(onSaveProgress).toHaveBeenCalledTimes(1);
    expect(onSaveProgress).toHaveBeenCalledWith(15_000, 80_000);
    assertNoReadPayload(onSaveProgress.mock.calls);

    onSaveProgress.mockClear();
    fireEvent.click(screen.getByRole("button", { name: "+15s" }));
    expect(onSaveProgress).toHaveBeenCalledWith(30_000, 80_000);
    assertNoReadPayload(onSaveProgress.mock.calls);
  });

  it("saves the latest position when the progress effect cleans up", () => {
    const firstSave = vi.fn();
    const secondSave = vi.fn();
    const attachment = mediaAttachment({
      url: "https://cdn.example.com/episode.mp3",
      kind: "audio",
    });
    const { container, rerender } = render(
      <CleanMediaPlayerBar attachment={attachment} onSaveProgress={firstSave} onClose={vi.fn()} />,
    );
    installMediaClock(mediaElement(container, "audio"), 21, 90);

    // This cleanup is the same one registered for unmount. Swapping the callback
    // runs it while the media element is still attached.
    rerender(<CleanMediaPlayerBar attachment={attachment} onSaveProgress={secondSave} onClose={vi.fn()} />);

    expect(firstSave).toHaveBeenCalledTimes(1);
    expect(firstSave).toHaveBeenCalledWith(21_000, 90_000);
    assertNoReadPayload(firstSave.mock.calls);
    expect(secondSave).not.toHaveBeenCalled();
  });

  it("closes through onClose and does not emit a read-state mutation", () => {
    const onSaveProgress = vi.fn();
    const onClose = vi.fn();
    render(
      <CleanMediaPlayerBar attachment={episode} onSaveProgress={onSaveProgress} onClose={onClose} />,
    );

    fireEvent.click(screen.getByRole("button", { name: "关闭播放栏" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onSaveProgress).not.toHaveBeenCalled();
    expect(screen.queryByText("标为已读")).not.toBeInTheDocument();
  });

  it("hides the story cluster when there are no duplicates", () => {
    const onSelectDuplicate = vi.fn();
    const { container } = render(
      <StoryClusterDrawer
        cluster={{ duplicate_count: 0, duplicates: [] }}
        onSelectDuplicate={onSelectDuplicate}
      />,
    );

    expect(container.innerHTML).toBe("");
    expect(onSelectDuplicate).not.toHaveBeenCalled();
  });

  it("keeps a peer list available when duplicate_count is zero but peers exist", () => {
    render(
      <StoryClusterDrawer
        cluster={{
          duplicate_count: 0,
          duplicates: [
            {
              document_id: "d9",
              source_title: "Wire",
              title: "Same story",
              published_at: 1_700_000_000,
            },
          ],
        }}
        onSelectDuplicate={vi.fn()}
      />,
    );

    expect(screen.getByRole("button", { name: /\+1 个来源/ })).toBeInTheDocument();
  });

  it("expands +N 个来源 and selects a peer story", () => {
    const onSelectDuplicate = vi.fn();
    render(
      <StoryClusterDrawer
        cluster={{
          duplicate_count: 2,
          duplicates: [
            {
              document_id: "d1",
              source_title: "Source A",
              title: "Peer one",
              published_at: 1_700_000_000,
            },
            {
              document_id: "d2",
              source_title: null,
              title: "Peer two",
              published_at: 1_700_000_100,
            },
          ],
        }}
        onSelectDuplicate={onSelectDuplicate}
      />,
    );

    const toggle = screen.getByRole("button", { name: /\+2 个来源/ });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Peer one")).not.toBeInTheDocument();

    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("Peer one")).toBeInTheDocument();
    expect(screen.getByText("Source A")).toBeInTheDocument();
    expect(screen.getByText("Peer two")).toBeInTheDocument();
    expect(onSelectDuplicate).not.toHaveBeenCalled();

    const readButtons = screen.getAllByRole("button", { name: "阅读此报道" });
    const firstPeer = readButtons[0];
    const secondPeer = readButtons[1];
    if (!firstPeer || !secondPeer) {
      throw new Error("expected both duplicate actions");
    }
    fireEvent.click(firstPeer);
    expect(onSelectDuplicate).toHaveBeenCalledWith("d1");
    fireEvent.click(secondPeer);
    expect(onSelectDuplicate).toHaveBeenCalledWith("d2");
    expect(onSelectDuplicate).toHaveBeenCalledTimes(2);

    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Peer one")).not.toBeInTheDocument();
  });
});

const UNTRUSTED_ARTICLE = [
  "<p>Readable sentence</p>",
  "<script>alert(1)</script>",
  '<iframe src="https://evil.example/frame"></iframe>',
  '<object data="https://evil.example/obj"></object>',
  '<embed src="https://evil.example/plugin">',
  '<svg onload="alert(1)"></svg>',
  '<img src="https://cdn.example.com/ok.webp" alt="ok" onerror="alert(1)" onload="alert(2)" srcset="javascript:alert(1) 1x, https://cdn.example.com/ok-2.webp 2x">',
  '<img src="data:image/svg+xml;utf8,<svg onload=alert(1)>" alt="svg">',
  '<img src="data:image/png;base64,AAAA" alt="raster">',
  '<a href="javascript:alert(1)">bad link</a>',
  '<a href="https://example.com/story">good link</a>',
  '<audio autoplay><source src="https://cdn.example.com/a.mp3" type="audio/mpeg"><source src="javascript:alert(1)"></audio>',
  '<video autoplay poster="javascript:alert(1)" src="https://cdn.example.com/v.mp4"></video>',
].join("");

function sanitizedArticle(): { clean: string; host: HTMLDivElement } {
  const clean = sanitizeArticleHtml(UNTRUSTED_ARTICLE);
  const host = document.createElement("div");
  host.innerHTML = clean;
  return { clean, host };
}

describe("sanitizeArticleHtml", () => {
  it("strips script, iframe, object, event handlers, javascript URLs, and svg data images", () => {
    const { clean, host } = sanitizedArticle();
    const lower = clean.toLowerCase();

    expect(host.querySelector("script")).toBeNull();
    expect(host.querySelector("iframe")).toBeNull();
    expect(host.querySelector("object")).toBeNull();
    expect(host.querySelector("embed")).toBeNull();
    expect(host.querySelector("svg")).toBeNull();
    expect(lower).not.toContain("<script");
    expect(lower).not.toContain("<iframe");
    expect(lower).not.toContain("<object");
    expect(lower).not.toContain("<embed");
    expect(lower).not.toContain("<svg");
    expect(lower).not.toContain("javascript:");
    expect(lower).not.toContain("onerror");
    expect(lower).not.toContain("onload");
    expect(lower).not.toContain("autoplay");
    expect(lower).not.toContain("svg+xml");
    expect(lower).not.toContain("evil.example");
    expect(lower).not.toContain("alert(1)");
    expect(lower).toContain("readable sentence");
    expect(host.textContent).toContain("bad link");
    expect(host.textContent).toContain("good link");
  });

  it("hardens surviving images, links, and media controls", () => {
    const { host } = sanitizedArticle();
    const images = [...host.querySelectorAll("img")];
    const safeImg = images.find((img) => img.getAttribute("src") === "https://cdn.example.com/ok.webp");
    if (!safeImg) {
      throw new Error("expected the https image to survive");
    }

    expect(images.some((img) => img.getAttribute("src") === "data:image/png;base64,AAAA")).toBe(true);
    expect(images.some((img) => (img.getAttribute("src") ?? "").toLowerCase().includes("svg+xml"))).toBe(false);
    for (const img of images) {
      expect(img.getAttribute("loading")).toBe("lazy");
      expect(img.getAttribute("referrerpolicy")).toBe("no-referrer");
      expect(img.hasAttribute("onerror")).toBe(false);
      expect(img.hasAttribute("onload")).toBe(false);
    }
    const srcset = safeImg.getAttribute("srcset") ?? "";
    expect(srcset).toContain("https://cdn.example.com/ok-2.webp");
    expect(srcset.toLowerCase()).not.toContain("javascript:");

    const link = host.querySelector('a[href="https://example.com/story"]');
    if (!(link instanceof HTMLAnchorElement)) {
      throw new Error("expected the https link to survive");
    }
    expect(link.getAttribute("rel")).toBe("noopener noreferrer");
    expect(link.getAttribute("target")).toBe("_blank");
    expect(link.getAttribute("referrerpolicy")).toBe("no-referrer");
    for (const anchor of host.querySelectorAll("a")) {
      const href = anchor.getAttribute("href");
      if (href === null) {
        continue;
      }
      expect(href).toMatch(/^(?:https?:|mailto:|#)/i);
    }

    const audio = host.querySelector("audio");
    if (!(audio instanceof HTMLAudioElement)) {
      throw new Error("expected audio to survive");
    }
    expect(audio.hasAttribute("autoplay")).toBe(false);
    expect(audio.hasAttribute("controls")).toBe(true);
    expect(audio.getAttribute("preload")).toBe("none");
    const sources = [...host.querySelectorAll("source")];
    expect(sources.some((source) => source.getAttribute("src") === "https://cdn.example.com/a.mp3")).toBe(true);
    expect(
      sources.some((source) => (source.getAttribute("src") ?? "").toLowerCase().startsWith("javascript:")),
    ).toBe(false);

    const video = host.querySelector("video");
    if (!(video instanceof HTMLVideoElement)) {
      throw new Error("expected video to survive");
    }
    expect(video.getAttribute("src")).toBe("https://cdn.example.com/v.mp4");
    expect(video.getAttribute("poster")).toBeNull();
    expect(video.hasAttribute("autoplay")).toBe(false);
    expect(video.hasAttribute("controls")).toBe(true);
    expect(video.getAttribute("preload")).toBe("none");
  });
});

describe("HttpTransport M2 endpoints", () => {
  const captureRule = {
    list_url: "https://news.example.com/",
    item_selector: "article",
    title_selector: "h2",
    title_attr: null,
    link_selector: "a",
    link_attr: "href",
    summary_selector: "p",
    summary_attr: null,
    content_selector: null,
    author_selector: null,
    author_attr: null,
    published_selector: null,
    published_attr: null,
    image_selector: "img",
    image_attr: "src",
    media_selector: null,
    media_attr: null,
    thread_parent_selector: null,
    thread_parent_attr: null,
    use_json_ld: true,
    max_items: 20,
  } satisfies SiteCaptureRule;

  const streamQuery = {
    source_id: "src_1",
    subscription_id: null,
    folder: "News",
    view_mode: "gallery",
    filter: "unread",
    sort_mode: "chronological",
    collapse_stories: true,
    limit: 30,
    cursor: { published_at: 10, document_id: "doc_0", offset: null },
  } satisfies DocumentStreamQuery;

  const streamPage = {
    items: [],
    next_cursor: null,
    total_matching: 4,
    head_seq: 12,
  } satisfies DocumentStreamPage;

  const documentView = {
    id: "doc/a b",
    source_id: "src_1",
    kind: "stream_item",
    canonical_url: "https://example.com/post",
    title: "Detail",
    author: "Ada",
    summary: "Summary",
    content_html: "<p>Body</p>",
    plain_text: "Body",
    has_extracted_content: true,
    published_at: 20,
    created_at: 21,
    state: {
      document_id: "doc/a b",
      is_read: false,
      is_starred: true,
      read_later_at: null,
      progress_observed_at: null,
      cursor: null,
    },
    coordinates: null,
  } satisfies DocumentView;

  const discoverRequest = {
    url: "https://news.example.com/path",
    rsshub_base_url: "https://rsshub.example.com",
  } satisfies SiteDiscoverRequest;

  const discoverResponse = {
    normalized_site_url: "https://news.example.com/path",
    page_title: "News",
    candidates: [],
  } satisfies SiteDiscoverResponse;

  const previewRequest = { rule: captureRule } satisfies PreviewCaptureRequest;

  const previewResponse = {
    resolved_url: "https://news.example.com/",
    page_title: "News",
    items: [],
  } satisfies PreviewCaptureResponse;

  const subscribeRequest = {
    rule: captureRule,
    catalog_id: "cat_1",
    title: "Example",
    folder: "News",
    view_mode: "article",
  } satisfies SubscribeCaptureRequest;

  const capturedSource = {
    id: "src_cap",
    kind: "web_capture",
    title: "Captured site",
    site_url: "https://news.example.com/",
    feed_url: null,
    etag: null,
    last_modified: null,
    backoff_until: null,
    fetch_status: null,
    created_at: 1,
    updated_at: 2,
  } satisfies Source;

  const capturedSubscription = {
    id: "sub_cap",
    source_id: "src_cap",
    folder: "News",
    title_override: null,
    view_mode: "article",
    is_muted: false,
    is_paused: false,
    sort_order: 0,
    created_at: 1,
    updated_at: 2,
  } satisfies Subscription;

  const subscribeResponse = {
    source: capturedSource,
    subscription: capturedSubscription,
    refresh: {
      source_id: "src_cap",
      title: "Captured site",
      outcome: "updated",
      ingested_count: 3,
      http_status: 200,
      backoff_until: null,
      error: null,
    },
    head_seq: 8,
  } satisfies SubscribeSourceResponse;

  const catalogEntry = {
    id: "cat_1",
    name: "Example News",
    domain_pattern: "news.example.com",
    description: "Demo catalog",
    recommended_view_mode: "article",
    default_rule: captureRule,
  } satisfies SiteCatalogEntry;

  const filterRule = {
    id: "rule_1",
    name: "Mute ads",
    enabled: true,
    priority: 10,
    scope: { kind: "all" },
    match_mode: "all",
    conditions: [
      { field: "title", operator: "contains", value: "sponsored", case_sensitive: false },
    ],
    actions: { mark_read: true, star: null, read_later: null, override_view_mode: null },
    validation_state: "valid",
    invalid_reason: null,
    created_at: 1,
    updated_at: 2,
  } satisfies FilterRule;

  const applyResponse = {
    evaluated_documents: 5,
    matched_documents: 2,
    applied_commands: 2,
    head_seq: 9,
  } satisfies ApplyFilterRulesResponse;

  const explicitApply = { rule_ids: ["rule_1", "rule_2"] };

  const endpoints: ReadonlyArray<{
    name: string;
    url: string;
    method: "GET" | "POST";
    body?: unknown;
    response: unknown;
    expected: unknown;
    invoke: (transport: HttpTransport) => Promise<unknown>;
  }> = [
    {
      name: "queryDocumentStream",
      url: "/api/v1/documents/stream",
      method: "POST",
      body: streamQuery,
      response: streamPage,
      expected: streamPage,
      invoke: (transport) => transport.queryDocumentStream(streamQuery),
    },
    {
      name: "getDocument",
      url: `/api/v1/documents/detail?id=${encodeURIComponent(documentView.id)}`,
      method: "GET",
      response: documentView,
      expected: documentView,
      invoke: (transport) => transport.getDocument(documentView.id),
    },
    {
      name: "discoverSite",
      url: "/api/v1/sources/discover",
      method: "POST",
      body: discoverRequest,
      response: discoverResponse,
      expected: discoverResponse,
      invoke: (transport) => transport.discoverSite(discoverRequest),
    },
    {
      name: "previewCapture",
      url: "/api/v1/sources/preview-capture",
      method: "POST",
      body: previewRequest,
      response: previewResponse,
      expected: previewResponse,
      invoke: (transport) => transport.previewCapture(previewRequest),
    },
    {
      name: "subscribeCapture",
      url: "/api/v1/sources/subscribe-capture",
      method: "POST",
      body: subscribeRequest,
      response: subscribeResponse,
      expected: subscribeResponse,
      invoke: (transport) => transport.subscribeCapture(subscribeRequest),
    },
    {
      name: "listSiteCatalog",
      url: "/api/v1/sources/catalog",
      method: "GET",
      response: [catalogEntry],
      expected: [catalogEntry],
      invoke: (transport) => transport.listSiteCatalog(),
    },
    {
      name: "listFilterRules",
      url: "/api/v1/rules",
      method: "GET",
      response: [filterRule],
      expected: [filterRule],
      invoke: (transport) => transport.listFilterRules(),
    },
    {
      name: "applyFilterRules",
      url: "/api/v1/rules/apply",
      method: "POST",
      body: explicitApply,
      response: applyResponse,
      expected: applyResponse,
      invoke: (transport) => transport.applyFilterRules(explicitApply),
    },
    {
      name: "applyFilterRules default",
      url: "/api/v1/rules/apply",
      method: "POST",
      body: { rule_ids: null },
      response: applyResponse,
      expected: applyResponse,
      invoke: (transport) => transport.applyFilterRules(),
    },
  ];

  it.each(endpoints)("$name uses $method $url", async (endpoint) => {
    const fetchMock = installFetchMock();
    fetchMock.mockResolvedValue(jsonResponse(endpoint.response));
    await expect(endpoint.invoke(new HttpTransport())).resolves.toEqual(endpoint.expected);
    expectEndpoint(fetchMock, endpoint.url, endpoint.method, endpoint.body);
  });

  it("returns null from getDocument on HTTP 404 without reading the body", async () => {
    const fetchMock = installFetchMock();
    fetchMock.mockResolvedValue({
      ok: false,
      status: 404,
      json: () => Promise.reject(new Error("404 body should not be read")),
    } as Response);

    await expect(new HttpTransport().getDocument("missing doc")).resolves.toBeNull();
    expectEndpoint(
      fetchMock,
      `/api/v1/documents/detail?id=${encodeURIComponent("missing doc")}`,
      "GET",
    );
  });

  it("throws TransportError when getDocument fails with a non-404 status", async () => {
    const fetchMock = installFetchMock();
    fetchMock.mockResolvedValue(
      jsonResponse({ code: "internal", message: "boom", retryable: true }, 500),
    );

    await expect(new HttpTransport().getDocument("doc_missing")).rejects.toBeInstanceOf(TransportError);
    await expect(new HttpTransport().getDocument("doc_missing")).rejects.toMatchObject({
      name: "TransportError",
      message: "boom",
      payload: { code: "internal", message: "boom", retryable: true },
    });
    expect(fetchMock).toHaveBeenCalledTimes(2);
    const first = fetchMock.mock.calls[0];
    if (!first) {
      throw new Error("fetch was not called");
    }
    expect(first[0]).toBe("/api/v1/documents/detail?id=doc_missing");
  });
});
