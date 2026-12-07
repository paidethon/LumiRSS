"""OPML export, import preview, and merge-import routes."""

from typing import Annotated

from fastapi import APIRouter, Query, Request, Response
from fastapi.responses import JSONResponse

from lumirss.deps import _get_control_adapter
from lumirss.models import OpmlImportPreview, OpmlImportResult
from lumirss.opml import MAX_OPML_BYTES, OpmlService, OpmlTooLarge

router = APIRouter()


async def _read_bounded_opml(request: Request) -> bytes:
    chunks: list[bytes] = []
    total = 0
    async for chunk in request.stream():
        total += len(chunk)
        if total > MAX_OPML_BYTES:
            raise OpmlTooLarge("OPML file exceeds the 2 MiB limit.")
        chunks.append(chunk)
    return b"".join(chunks)


@router.get("/api/v1/opml/export")
async def opml_export(
    request: Request,
    subscription_refs: Annotated[list[str] | None, Query()] = None,
    category_ids: Annotated[list[str] | None, Query()] = None,
) -> Response:
    control = _get_control_adapter(request)
    if subscription_refs is None and category_ids is None:
        xml = await control.export_opml()
    else:
        service = OpmlService(control)
        xml = await service.export_selected(subscription_refs, category_ids)
    return Response(
        content=xml,
        media_type="text/x-opml; charset=utf-8",
        headers={
            "Content-Disposition": 'attachment; filename="LumiRSS-subscriptions.opml"'
        },
    )


@router.post("/api/v1/opml/import/preview", response_model=OpmlImportPreview)
async def opml_import_preview(request: Request) -> dict[str, object]:
    data = await _read_bounded_opml(request)
    service = OpmlService(_get_control_adapter(request))
    return await service.preview(data)


@router.post(
    "/api/v1/opml/import",
    response_model=OpmlImportResult,
    response_model_exclude_none=False,
)
async def opml_import(
    request: Request,
    selected_indexes: str | None = None,
) -> dict[str, object] | JSONResponse:
    data = await _read_bounded_opml(request)
    service = OpmlService(_get_control_adapter(request))
    try:
        selected = service._parse_selected(selected_indexes)
    except ValueError as exc:
        return JSONResponse(
            status_code=400,
            content={
                "error": {
                    "type": "invalid_selection",
                    "message": f"selected_indexes 参数非法：{exc}",
                }
            },
        )
    return await service.import_opml(data, selected)
