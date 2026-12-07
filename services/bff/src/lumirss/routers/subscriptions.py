"""Subscriptions, categories, and FreshRSS web-UI escape hatch routes."""

from fastapi import APIRouter, Request, Response
from fastapi.responses import JSONResponse
from pydantic import BaseModel, Field, model_validator

from lumirss.deps import _get_control_adapter
from lumirss.models import (
    Category,
    FreshRssNativeUrl,
    FreshRssUiInfo,
    Subscription,
)
from lumirss.subscriptionref import decode_subscription_ref

router = APIRouter()


class SubscriptionCreate(BaseModel):
    feedUrl: str = Field(min_length=1)
    categoryId: str | None = None
    title: str | None = None


class SubscriptionPatch(BaseModel):
    categoryId: str | None = Field(default=None, min_length=1)
    newCategoryLabel: str | None = Field(default=None, min_length=1)

    @model_validator(mode="after")
    def exactly_one_target(self) -> "SubscriptionPatch":
        if (self.categoryId is None) == (self.newCategoryLabel is None):
            raise ValueError(
                "Provide exactly one of 'categoryId' or 'newCategoryLabel'."
            )
        return self


class CategoryPatch(BaseModel):
    label: str = Field(min_length=1)


def _subscription_json(subscription) -> dict[str, object]:
    return {
        "subscriptionRef": subscription.subscription_ref,
        "title": subscription.title,
        "feedUrl": subscription.feed_url,
        "category": (
            {"id": subscription.category_id, "label": subscription.category_label}
            if subscription.category_id is not None
            and subscription.category_label is not None
            else None
        ),
    }


async def _source_cap_denial(request: Request) -> JSONResponse | None:
    from lumirss.user_quotas import UserQuotaStore
    from lumirss.user_scope import current_user_id

    uid = current_user_id()
    if not uid:
        return None
    try:
        caps = await UserQuotaStore(request.app.state.control_db).caps_for(uid)
    except Exception:  # noqa: BLE001
        return None
    max_sources = caps.get("maxSources")
    if not max_sources:
        return None
    await request.app.state.db.migrate()
    row = await request.app.state.db.fetch_one("SELECT COUNT(*) AS n FROM search_feeds", ())
    current = int(row["n"]) if row else 0
    if current < max_sources:
        return None
    return JSONResponse(
        status_code=429,
        content={
            "error": {
                "type": "quota_exceeded",
                "message": (
                    f"已达到管理员设置的来源上限（{current}/{max_sources}）。"
                    "如需增加订阅来源，请联系运营者调整额度策略。"
                ),
                "maxSources": max_sources,
                "current": current,
            }
        },
    )


@router.get(
    "/api/v1/subscriptions",
    response_model=list[Subscription],
    response_model_exclude_none=False,
)
async def subscriptions(request: Request) -> list[dict[str, object]]:
    control = _get_control_adapter(request)
    return [
        _subscription_json(subscription)
        for subscription in await control.list_subscriptions()
    ]


@router.get("/api/v1/categories", response_model=list[Category])
async def categories(request: Request) -> list[dict[str, str]]:
    control = _get_control_adapter(request)
    return [
        {"id": category.id, "label": category.label}
        for category in await control.list_categories()
    ]


@router.post(
    "/api/v1/subscriptions",
    status_code=201,
    response_model=Subscription,
    response_model_exclude_none=False,
)
async def create_subscription(
    subscription: SubscriptionCreate, request: Request
) -> dict[str, object] | JSONResponse:
    denial = await _source_cap_denial(request)
    if denial is not None:
        return denial
    control = _get_control_adapter(request)
    created = await control.subscribe(
        subscription.feedUrl,
        category_id=subscription.categoryId,
        title=subscription.title,
    )
    return _subscription_json(created)


@router.patch("/api/v1/subscriptions/{subscription_ref}", status_code=204)
async def update_subscription(
    subscription_ref: str,
    update: SubscriptionPatch,
    request: Request,
) -> Response:
    stream_id = decode_subscription_ref(subscription_ref)
    control = _get_control_adapter(request)
    if update.newCategoryLabel is not None:
        await control.move_to_new_category(stream_id, update.newCategoryLabel)
    else:
        assert update.categoryId is not None
        await control.move_category(stream_id, update.categoryId)
    return Response(status_code=204)


@router.delete("/api/v1/subscriptions/{subscription_ref}", status_code=204)
async def delete_subscription(
    subscription_ref: str,
    request: Request,
) -> Response:
    stream_id = decode_subscription_ref(subscription_ref)
    control = _get_control_adapter(request)
    await control.unsubscribe(stream_id)
    return Response(status_code=204)


@router.patch("/api/v1/categories/{category_id:path}", status_code=204)
async def rename_category(
    category_id: str, update: CategoryPatch, request: Request
) -> Response:
    control = _get_control_adapter(request)
    await control.rename_category(category_id, update.label)
    return Response(status_code=204)


@router.get(
    "/api/v1/freshrss-ui",
    response_model=FreshRssUiInfo,
    response_model_exclude_none=False,
)
async def freshrss_ui(request: Request) -> dict[str, str | None]:
    try:
        await request.app.state.db.migrate()
        row = await request.app.state.db.fetch_one(
            "SELECT public_url FROM freshrss_binding WHERE id = 1"
        )
    except Exception:  # noqa: BLE001
        return {"url": None}
    url = str(row["public_url"]) if row and row["public_url"] else None
    return {"url": url or None}


@router.get(
    "/api/v1/freshrss/native-url",
    response_model=FreshRssNativeUrl,
)
async def freshrss_native_url(request: Request) -> Response:
    try:
        await request.app.state.db.migrate()
        row = await request.app.state.db.fetch_one(
            "SELECT public_url, username FROM freshrss_binding WHERE id = 1"
        )
    except Exception:  # noqa: BLE001
        row = None
    origin = str(row["public_url"] or "").rstrip("/") if row else ""
    username = str(row["username"] or "") if row else ""
    if not origin or not username:
        return JSONResponse(
            status_code=409,
            content={
                "error": {
                    "type": "freshrss_native_url_unavailable",
                    "message": "FreshRSS 绑定尚未完成或未配置浏览器可达地址，原生界面入口暂不可用。",
                }
            },
        )
    return JSONResponse(content={"origin": origin, "username": username})
