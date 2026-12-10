"""Budget kill switch for the ClipLite diagnostics project.

Cloud Billing publishes the project's budget status to a Pub/Sub topic several
times a day. When the actual cost for the period reaches the budget, this
function detaches the billing account from ONE project: the one named by the
TARGET_PROJECT_ID environment variable (set by Terraform). The project id is
never taken from the message.

Detaching billing stops every paid service in the project until someone
re-links a billing account, which is why the project is dedicated to the
diagnostics backend.

Safety:
- DRY_RUN defaults to true: the function reads the billing state and logs what
  it would do, but writes nothing. Set DRY_RUN=false after the dry-run test.
- Idempotent: a duplicate or late message for a project whose billing is
  already off does nothing.
- Anything unparsable is ignored (and logged), never treated as "over budget".
"""

from __future__ import annotations

import base64
import binascii
import json
import logging
import math
import os
from typing import Any, Optional, Protocol

import functions_framework

log = logging.getLogger("killswitch")
logging.basicConfig(level=logging.INFO)


def _amount(value: Any) -> Optional[float]:
    """A finite number from a JSON number or numeric string, else None."""
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        number = float(value)
    elif isinstance(value, str):
        try:
            number = float(value.strip())
        except ValueError:
            return None
    else:
        return None
    return number if math.isfinite(number) else None


def should_disable(payload: Any, project_id: Optional[str]) -> bool:
    """True only when actual cost has reached a positive budget.

    `payload` is the budget notification JSON. Forecasts and threshold fields
    are ignored on purpose: only `costAmount >= budgetAmount` counts.
    """
    if not project_id or not str(project_id).strip():
        return False
    if not isinstance(payload, dict):
        return False
    cost = _amount(payload.get("costAmount"))
    budget = _amount(payload.get("budgetAmount"))
    if cost is None or budget is None or budget <= 0:
        return False
    return cost >= budget


def decode_message(data: Any) -> Optional[dict]:
    """The budget payload from a Pub/Sub CloudEvent's data, or None."""
    try:
        raw = base64.b64decode(data["message"]["data"], validate=True)
        decoded = json.loads(raw)
    except (TypeError, KeyError, ValueError, binascii.Error):
        return None
    return decoded if isinstance(decoded, dict) else None


def dry_run_enabled(value: Optional[str]) -> bool:
    """Dry run unless DRY_RUN is explicitly false/0/no (a typo stays safe)."""
    if value is None:
        return True
    return value.strip().lower() not in ("false", "0", "no")


class Billing(Protocol):
    def get_billing_enabled(self, project_name: str) -> bool: ...

    def disable_billing(self, project_name: str) -> None: ...


def handle(payload: Any, project_id: Optional[str], billing: Billing, dry_run: bool) -> str:
    """Decide and act. Returns what happened, for logs and tests."""
    if not should_disable(payload, project_id):
        return "under-budget"

    name = f"projects/{project_id.strip()}"
    if not billing.get_billing_enabled(name):
        return "already-disabled"
    if dry_run:
        return "dry-run"
    billing.disable_billing(name)
    return "disabled"


class CloudBilling:
    """The real Cloud Billing API (imported lazily so the tests need no network)."""

    def __init__(self) -> None:
        from google.cloud import billing_v1

        self._types = billing_v1
        self._client = billing_v1.CloudBillingClient()

    def get_billing_enabled(self, project_name: str) -> bool:
        info = self._client.get_project_billing_info(name=project_name)
        return bool(info.billing_enabled)

    def disable_billing(self, project_name: str) -> None:
        # An empty billing account name detaches billing from the project.
        self._client.update_project_billing_info(
            name=project_name,
            project_billing_info=self._types.ProjectBillingInfo(billing_account_name=""),
        )


@functions_framework.cloud_event
def on_budget_alert(cloud_event) -> None:
    project_id = os.environ.get("TARGET_PROJECT_ID", "")
    dry_run = dry_run_enabled(os.environ.get("DRY_RUN"))

    payload = decode_message(cloud_event.data)
    if payload is None:
        # Returning (not raising) acks the message: retrying garbage never helps.
        log.warning("ignoring a message that is not a budget notification")
        return

    summary = {
        "project": project_id,
        "costAmount": payload.get("costAmount"),
        "budgetAmount": payload.get("budgetAmount"),
        "currencyCode": payload.get("currencyCode"),
        "dryRun": dry_run,
    }
    if not should_disable(payload, project_id):
        log.info("under budget, nothing to do: %s", json.dumps(summary))
        return

    # API errors propagate so Pub/Sub redelivers; handle() is idempotent.
    outcome = handle(payload, project_id, CloudBilling(), dry_run)
    if outcome == "dry-run":
        log.warning("DRY RUN: would detach billing from projects/%s: %s", project_id, json.dumps(summary))
    elif outcome == "disabled":
        log.warning("detached billing from projects/%s: %s", project_id, json.dumps(summary))
    else:
        log.info("%s: %s", outcome, json.dumps(summary))
