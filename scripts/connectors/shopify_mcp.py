#!/usr/bin/env python3
"""Zero-dependency Shopify Admin REST API MCP connector for Modesty."""
from __future__ import annotations

import os
from typing import Any

from _mcp_common import (
    clamp_int,
    http_json_request,
    run_mcp_server,
    tool_spec,
    truncate_text,
    validate_path_segment,
)


def _store() -> str:
    store = os.environ.get("SHOPIFY_STORE", "").strip()
    if not store:
        raise RuntimeError(
            "SHOPIFY_STORE is not set (configure the Shopify connector in Modesty)"
        )
    return store


def _token() -> str:
    tok = os.environ.get("SHOPIFY_ACCESS_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "SHOPIFY_ACCESS_TOKEN is not set (configure the Shopify connector in Modesty)"
        )
    return tok


def _api_version() -> str:
    version = (os.environ.get("SHOPIFY_API_VERSION") or "2024-10").strip() or "2024-10"
    return validate_path_segment(version, "SHOPIFY_API_VERSION")


def _api_base() -> str:
    return (
        f"https://{validate_path_segment(_store(), 'SHOPIFY_STORE')}"
        f"/admin/api/{_api_version()}"
    ).rstrip("/")


def _shopify_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    return http_json_request(
        method,
        f"{_api_base()}{path}",
        headers={
            "X-Shopify-Access-Token": _token(),
            "Accept": "application/json",
        },
        params=params,
        json_body=body,
    )


def _unwrap(resp: Any, key: str) -> dict[str, Any]:
    """Return the nested object under ``key`` (e.g. ``shop``), or ``resp`` itself."""
    if isinstance(resp, dict):
        inner = resp.get(key)
        if isinstance(inner, dict):
            return inner
        if isinstance(inner, list):
            return {}
        return resp
    return {}


def _unwrap_list(resp: Any, key: str) -> list[Any]:
    if isinstance(resp, list):
        return resp
    if isinstance(resp, dict):
        items = resp.get(key)
        if isinstance(items, list):
            return items
    return []


def _id(args: dict[str, Any], key: str) -> str:
    return validate_path_segment(args.get(key), key)


def _product_summary(product: Any) -> dict[str, Any]:
    p = product if isinstance(product, dict) else {}
    return {
        "id": p.get("id"),
        "title": p.get("title"),
        "handle": p.get("handle"),
        "status": p.get("status"),
        "vendor": p.get("vendor"),
        "product_type": p.get("product_type"),
        "body_html": truncate_text(str(p.get("body_html") or ""), 2000),
        "created_at": p.get("created_at"),
        "updated_at": p.get("updated_at"),
    }


def _order_summary(order: Any) -> dict[str, Any]:
    o = order if isinstance(order, dict) else {}
    return {
        "id": o.get("id"),
        "name": o.get("name"),
        "order_number": o.get("order_number"),
        "email": o.get("email"),
        "total_price": o.get("total_price"),
        "currency": o.get("currency"),
        "financial_status": o.get("financial_status"),
        "fulfillment_status": o.get("fulfillment_status"),
        "created_at": o.get("created_at"),
        "updated_at": o.get("updated_at"),
    }


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "shopify_whoami",
        "Verify the Shopify access token and return the shop profile.",
        read_only=True,
    ),
    tool_spec(
        "shopify_list_products",
        "List products in the Shopify store.",
        properties={
            "limit": {"type": "integer", "description": "Max products (1-250, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "shopify_get_product",
        "Get details for a specific Shopify product.",
        properties={
            "product_id": {"type": "integer", "description": "Shopify product ID."},
        },
        required=["product_id"],
        read_only=True,
    ),
    tool_spec(
        "shopify_list_orders",
        "List open orders in the Shopify store.",
        properties={
            "limit": {"type": "integer", "description": "Max orders (1-250, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "shopify_get_order",
        "Get details for a specific Shopify order.",
        properties={
            "order_id": {"type": "integer", "description": "Shopify order ID."},
        },
        required=["order_id"],
        read_only=True,
    ),
    tool_spec(
        "shopify_create_product",
        "Create a new product in the Shopify store.",
        properties={
            "product": {
                "type": "object",
                "description": "Product object to create (e.g. title, body_html, vendor, product_type, status).",
                "additionalProperties": True,
            },
        },
        required=["product"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "shopify_whoami":
        shop = _unwrap(_shopify_request("GET", "/shop.json"), "shop")
        return {
            "id": shop.get("id"),
            "name": shop.get("name"),
            "email": shop.get("email"),
            "domain": shop.get("domain"),
            "myshopify_domain": shop.get("myshopify_domain"),
            "plan_name": shop.get("plan_name"),
            "currency": shop.get("currency"),
            "timezone": shop.get("timezone"),
            "country_code": shop.get("country_code"),
            "country_name": shop.get("country_name"),
        }

    if name == "shopify_list_products":
        limit = clamp_int(args.get("limit"), 20, 1, 250)
        items = _unwrap_list(
            _shopify_request("GET", "/products.json", params={"limit": limit}),
            "products",
        )
        return [_product_summary(p) for p in items]

    if name == "shopify_get_product":
        product = _unwrap(
            _shopify_request("GET", f"/products/{_id(args, 'product_id')}.json"),
            "product",
        )
        return _product_summary(product)

    if name == "shopify_list_orders":
        limit = clamp_int(args.get("limit"), 20, 1, 250)
        items = _unwrap_list(
            _shopify_request(
                "GET",
                "/orders.json",
                params={"status": "open", "limit": limit},
            ),
            "orders",
        )
        return [_order_summary(o) for o in items]

    if name == "shopify_get_order":
        order = _unwrap(
            _shopify_request("GET", f"/orders/{_id(args, 'order_id')}.json"),
            "order",
        )
        return _order_summary(order)

    if name == "shopify_create_product":
        product = args.get("product")
        if not isinstance(product, dict):
            raise ValueError("product must be an object")
        res = _unwrap(
            _shopify_request("POST", "/products.json", body={"product": product}),
            "product",
        )
        return {
            "id": res.get("id"),
            "title": res.get("title"),
            "handle": res.get("handle"),
            "status": res.get("status"),
            "created_at": res.get("created_at"),
            "updated_at": res.get("updated_at"),
        }

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-shopify", TOOLS, _call_tool)
