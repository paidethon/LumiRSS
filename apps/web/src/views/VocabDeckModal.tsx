import React, { useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  LumiTransport,
  VocabCard,
  VocabReviewRating,
  VocabStatsSnapshot,
} from "@lumi/contracts";
import { Badge, Button, FsrsReviewCard, ModalDialog, StatusBanner } from "@lumi/ui";

export interface VocabJumpTarget {
  document_id: string;
  chapter_index: number;
  block_index: number;
  sentence_index: number;
}

export interface VocabDeckModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  fallbackCards?: readonly VocabCard[];
  onJumpToContext: (target: VocabJumpTarget) => void;
}

const RATING_LABELS: Record<VocabReviewRating, string> = {
  again: "重来 (Again)",
  hard: "困难 (Hard)",
  good: "良好 (Good)",
  easy: "轻松 (Easy)",
};

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function formatScheduledDays(days: number): string {
  if (!Number.isFinite(days) || days <= 0) return "稍后";
  if (days < 1 / 24) {
    return `${Math.max(1, Math.round(days * 24 * 60))} 分钟后`;
  }
  if (days < 1) {
    return `${Math.max(1, Math.round(days * 24))} 小时后`;
  }
  return `${days.toFixed(days < 10 ? 1 : 0)} 天后`;
}

function deriveStats(cards: readonly VocabCard[]): VocabStatsSnapshot {
  const now = Date.now();
  let dueNow = 0;
  let newCount = 0;
  let learningCount = 0;
  let reviewCount = 0;
  let relearningCount = 0;
  let totalReviews = 0;

  for (const card of cards) {
    if (card.fsrs.due_at <= now) dueNow += 1;
    totalReviews += card.fsrs.reps;
    switch (card.fsrs.state) {
      case "new":
        newCount += 1;
        break;
      case "learning":
        learningCount += 1;
        break;
      case "review":
        reviewCount += 1;
        break;
      case "relearning":
        relearningCount += 1;
        break;
      default: {
        const unreachable: never = card.fsrs.state;
        return unreachable;
      }
    }
  }

  return {
    total_cards: cards.length,
    due_now: dueNow,
    new_count: newCount,
    learning_count: learningCount,
    review_count: reviewCount,
    relearning_count: relearningCount,
    total_reviews: totalReviews,
  };
}

export function VocabDeckModal({
  open,
  onOpenChange,
  transport,
  fallbackCards = [],
  onJumpToContext,
}: VocabDeckModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [filterMode, setFilterMode] = useState<"due" | "all">("due");
  const [queueIndex, setQueueIndex] = useState(0);
  const [feedback, setFeedback] = useState<{
    tone: "success" | "warning" | "danger" | "info";
    message: string;
  } | null>(null);

  const canListCards = typeof transport.listVocabCards === "function";
  const canGetStats = typeof transport.getVocabStats === "function";
  const canReview = typeof transport.reviewVocabCard === "function";

  const cardsQuery = useQuery({
    queryKey: ["vocab-cards", filterMode],
    enabled: open && canListCards,
    queryFn: () => {
      if (typeof transport.listVocabCards !== "function") {
        return Promise.resolve([]);
      }
      return transport.listVocabCards(filterMode === "due");
    },
  });

  const statsQuery = useQuery({
    queryKey: ["vocab-stats"],
    enabled: open && canGetStats,
    queryFn: () => {
      if (typeof transport.getVocabStats !== "function") {
        return Promise.reject(new Error("getVocabStats unavailable"));
      }
      return transport.getVocabStats();
    },
  });

  const cards = useMemo(() => {
    if (canListCards) {
      return cardsQuery.data ?? [];
    }
    if (filterMode === "due") {
      const now = Date.now();
      return fallbackCards.filter((card) => card.fsrs.due_at <= now);
    }
    return [...fallbackCards];
  }, [canListCards, cardsQuery.data, fallbackCards, filterMode]);

  const stats = useMemo<VocabStatsSnapshot>(() => {
    if (statsQuery.data) return statsQuery.data;
    if (canListCards && filterMode === "all" && cardsQuery.data) {
      return deriveStats(cardsQuery.data);
    }
    if (fallbackCards.length > 0) {
      return deriveStats(fallbackCards);
    }
    return deriveStats(cards);
  }, [statsQuery.data, canListCards, filterMode, cardsQuery.data, fallbackCards, cards]);

  const safeIndex = cards.length > 0 ? Math.min(queueIndex, cards.length - 1) : 0;
  const currentCard = cards[safeIndex] ?? null;

  const reviewMutation = useMutation({
    mutationFn: ({ cardId, rating }: { cardId: string; rating: VocabReviewRating }) => {
      if (typeof transport.reviewVocabCard !== "function") {
        return Promise.reject(new Error("当前环境未提供 FSRS 复习评分接口"));
      }
      return transport.reviewVocabCard({
        card_id: cardId,
        rating,
        now_ms: null,
      });
    },
    onSuccess: (res, variables) => {
      setFeedback({
        tone: "success",
        message: `已评分“${res.card.word}”：${RATING_LABELS[variables.rating]}，下次复习 ${formatScheduledDays(res.review.scheduled_days)}`,
      });
      if (filterMode === "all" && cards.length > 1) {
        setQueueIndex((idx) => (idx + 1) % cards.length);
      } else {
        setQueueIndex(0);
      }
      void queryClient.invalidateQueries({ queryKey: ["vocab-cards"] });
      void queryClient.invalidateQueries({ queryKey: ["vocab-stats"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
    onError: (err) => {
      setFeedback({ tone: "danger", message: errorText(err) });
    },
  });

  const deleteMutation = useMutation({
    mutationFn: (cardId: string) =>
      transport.commitEvents([{ op: "delete_vocab_card", id: cardId }]),
    onSuccess: () => {
      setFeedback({ tone: "info", message: "已从生词本移除该词条" });
      setQueueIndex((idx) => Math.max(0, idx - 1));
      void queryClient.invalidateQueries({ queryKey: ["vocab-cards"] });
      void queryClient.invalidateQueries({ queryKey: ["vocab-stats"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
    onError: (err) => {
      setFeedback({ tone: "danger", message: errorText(err) });
    },
  });

  const handleJump = (target: VocabJumpTarget): void => {
    onOpenChange(false);
    onJumpToContext(target);
  };

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="生词本复习 (FSRS-5)"
      description="按 FSRS-5 记忆曲线调度复习。跳回原句语境不会自动标记文档已读。"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        <dl
          aria-label="生词本统计"
          style={{
            margin: 0,
            display: "grid",
            gridTemplateColumns: "repeat(auto-fit, minmax(84px, 1fr))",
            gap: 8,
            padding: "10px 12px",
            borderRadius: "var(--lumi-radius-md)",
            border: "1px solid var(--lumi-border)",
            background: "var(--lumi-bg-subtle)",
          }}
        >
          <StatCell label="待复习" value={stats.due_now} accent={stats.due_now > 0} />
          <StatCell label="全部生词" value={stats.total_cards} />
          <StatCell label="新词" value={stats.new_count} />
          <StatCell label="学习中" value={stats.learning_count} />
          <StatCell label="复习中" value={stats.review_count} />
          <StatCell label="累计复习" value={stats.total_reviews} />
        </dl>

        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 8,
          }}
        >
          <div role="group" aria-label="生词筛选" style={{ display: "flex", gap: 6 }}>
            <Button
              size="sm"
              variant={filterMode === "due" ? "primary" : "secondary"}
              aria-pressed={filterMode === "due"}
              onClick={() => {
                setFilterMode("due");
                setQueueIndex(0);
              }}
            >
              待复习 ({stats.due_now})
            </Button>
            <Button
              size="sm"
              variant={filterMode === "all" ? "primary" : "secondary"}
              aria-pressed={filterMode === "all"}
              onClick={() => {
                setFilterMode("all");
                setQueueIndex(0);
              }}
            >
              全部生词 ({stats.total_cards})
            </Button>
          </div>

          {cards.length > 0 ? (
            <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <Button
                size="sm"
                variant="ghost"
                disabled={safeIndex <= 0}
                onClick={() => setQueueIndex((idx) => Math.max(0, idx - 1))}
              >
                ← 上一张
              </Button>
              <Badge tone="neutral">
                {safeIndex + 1} / {cards.length}
              </Badge>
              <Button
                size="sm"
                variant="ghost"
                disabled={safeIndex >= cards.length - 1}
                onClick={() => setQueueIndex((idx) => Math.min(cards.length - 1, idx + 1))}
              >
                下一张 →
              </Button>
            </div>
          ) : null}
        </div>

        {!canReview ? (
          <StatusBanner tone="warning" message="当前环境未提供 FSRS 复习评分接口，仅支持浏览与跳回原句。" />
        ) : null}

        {feedback ? (
          <StatusBanner
            tone={feedback.tone}
            message={feedback.message}
            onDismiss={() => setFeedback(null)}
          />
        ) : null}

        {cardsQuery.isError ? (
          <StatusBanner tone="danger" message={errorText(cardsQuery.error)} />
        ) : null}

        {canListCards && cardsQuery.isLoading ? (
          <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)", padding: "12px 0" }}>
            正在加载生词复习队列…
          </div>
        ) : currentCard ? (
          <FsrsReviewCard
            card={currentCard}
            submitting={reviewMutation.isPending || deleteMutation.isPending}
            enableKeyboardShortcuts={true}
            onRate={(cardId, rating) => {
              if (!canReview) {
                setFeedback({ tone: "warning", message: "当前环境未提供 FSRS 复习评分接口" });
                return;
              }
              if (reviewMutation.isPending) return;
              reviewMutation.mutate({ cardId, rating });
            }}
            onJumpToSource={handleJump}
            onDelete={(cardId) => {
              if (deleteMutation.isPending) return;
              deleteMutation.mutate(cardId);
            }}
          />
        ) : (
          <div
            style={{
              padding: "20px 14px",
              borderRadius: "var(--lumi-radius-md)",
              border: "1px solid var(--lumi-border)",
              background: "var(--lumi-bg-surface)",
              textAlign: "center",
              display: "flex",
              flexDirection: "column",
              alignItems: "center",
              gap: 10,
              fontSize: 13,
              color: "var(--lumi-fg-secondary)",
            }}
          >
            <span>
              {filterMode === "due"
                ? "当前没有到期待复习的生词。"
                : "生词本为空。在阅读器中双击单词或使用“查词”功能即可加入。"}
            </span>
            {filterMode === "due" && stats.total_cards > 0 ? (
              <Button
                size="sm"
                onClick={() => {
                  setFilterMode("all");
                  setQueueIndex(0);
                }}
              >
                浏览全部生词 ({stats.total_cards})
              </Button>
            ) : null}
          </div>
        )}

        {cards.length > 1 ? (
          <section
            aria-label="生词队列索引"
            style={{
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 10,
              display: "flex",
              flexWrap: "wrap",
              gap: 6,
            }}
          >
            {cards.slice(0, 24).map((card, idx) => (
              <Button
                key={card.id}
                size="sm"
                variant={idx === safeIndex ? "primary" : "ghost"}
                onClick={() => setQueueIndex(idx)}
              >
                {card.word}
              </Button>
            ))}
          </section>
        ) : null}
      </div>
    </ModalDialog>
  );
}

function StatCell({
  label,
  value,
  accent = false,
}: {
  label: string;
  value: number;
  accent?: boolean;
}): React.ReactElement {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
      <dt style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>{label}</dt>
      <dd
        style={{
          margin: 0,
          fontSize: 16,
          fontWeight: 700,
          color: accent ? "var(--lumi-accent)" : "var(--lumi-fg-primary)",
        }}
      >
        {value}
      </dd>
    </div>
  );
}
