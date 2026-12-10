"""Unit tests for the budget kill switch. No network: the billing client is a fake."""

import base64
import json

import pytest

import main

PROJECT = "cliplite-diag-test"


def payload(cost, budget, **extra):
    p = {
        "budgetDisplayName": "cliplite-diagnostics",
        "costAmount": cost,
        "budgetAmount": budget,
        "currencyCode": "USD",
        "costIntervalStart": "2026-12-01T08:00:00Z",
        "alertThresholdExceeded": 1.0,
    }
    p.update(extra)
    return p


# ---------------------------------------------------------------------------
# should_disable: the pure decision
# ---------------------------------------------------------------------------


class TestShouldDisable:
    def test_cost_below_budget_does_nothing(self):
        assert main.should_disable(payload(4.99, 5.0), PROJECT) is False

    def test_cost_equal_to_budget_disables(self):
        assert main.should_disable(payload(5.0, 5.0), PROJECT) is True

    def test_cost_above_budget_disables(self):
        assert main.should_disable(payload(7.25, 5.0), PROJECT) is True

    def test_threshold_alert_below_budget_does_nothing(self):
        # The 50% and 90% alerts arrive on the same topic.
        assert main.should_disable(payload(2.5, 5.0, alertThresholdExceeded=0.5), PROJECT) is False

    def test_forecast_only_does_nothing(self):
        # Only actual cost counts, never a forecast.
        p = payload(1.0, 5.0, forecastThresholdExceeded=1.0)
        assert main.should_disable(p, PROJECT) is False

    def test_numeric_strings_are_accepted(self):
        assert main.should_disable(payload("5.01", "5"), PROJECT) is True

    @pytest.mark.parametrize("missing", ["costAmount", "budgetAmount"])
    def test_missing_amount_does_nothing(self, missing):
        p = payload(9.0, 5.0)
        del p[missing]
        assert main.should_disable(p, PROJECT) is False

    @pytest.mark.parametrize("bad", [None, "", "abc", [], {}, True, float("nan"), float("inf")])
    def test_unparsable_amount_does_nothing(self, bad):
        assert main.should_disable(payload(bad, 5.0), PROJECT) is False
        assert main.should_disable(payload(9.0, bad), PROJECT) is False

    @pytest.mark.parametrize("budget", [0, 0.0, -5])
    def test_non_positive_budget_does_nothing(self, budget):
        # A zero budget would otherwise match a zero cost and cut billing at once.
        assert main.should_disable(payload(0.0, budget), PROJECT) is False

    @pytest.mark.parametrize("project", ["", None, "   "])
    def test_no_configured_project_does_nothing(self, project):
        assert main.should_disable(payload(9.0, 5.0), project) is False

    def test_not_a_dict_does_nothing(self):
        assert main.should_disable(["costAmount", 9], PROJECT) is False
        assert main.should_disable(None, PROJECT) is False


# ---------------------------------------------------------------------------
# decode_message: Pub/Sub CloudEvent data -> budget payload
# ---------------------------------------------------------------------------


def event_data(obj):
    raw = obj if isinstance(obj, bytes) else json.dumps(obj).encode()
    return {"message": {"data": base64.b64encode(raw).decode(), "attributes": {"budgetId": "b"}}}


class TestDecodeMessage:
    def test_round_trip(self):
        assert main.decode_message(event_data(payload(1, 5))) == payload(1, 5)

    @pytest.mark.parametrize(
        "data",
        [None, {}, {"message": {}}, {"message": {"data": "!!not base64!!"}}, event_data(b"not json"), event_data(b"[1, 2]")],
    )
    def test_garbage_gives_none(self, data):
        assert main.decode_message(data) is None


# ---------------------------------------------------------------------------
# handle: decision + idempotent action against a fake billing client
# ---------------------------------------------------------------------------


class FakeBilling:
    def __init__(self, enabled=True):
        self.enabled = enabled
        self.gets = []
        self.updates = []

    def get_billing_enabled(self, project_name):
        self.gets.append(project_name)
        return self.enabled

    def disable_billing(self, project_name):
        self.updates.append(project_name)
        self.enabled = False


class TestHandle:
    def test_under_budget_makes_no_api_calls(self):
        fake = FakeBilling()
        assert main.handle(payload(1.0, 5.0), PROJECT, fake, dry_run=False) == "under-budget"
        assert fake.gets == [] and fake.updates == []

    def test_over_budget_disables_own_project_only(self):
        fake = FakeBilling()
        # Fields that look like another project must never be used.
        p = payload(6.0, 5.0, projectId="someone-else", name="projects/someone-else")
        assert main.handle(p, PROJECT, fake, dry_run=False) == "disabled"
        assert fake.updates == [f"projects/{PROJECT}"]
        assert fake.gets == [f"projects/{PROJECT}"]

    def test_already_disabled_is_a_no_op(self):
        fake = FakeBilling(enabled=False)
        assert main.handle(payload(6.0, 5.0), PROJECT, fake, dry_run=False) == "already-disabled"
        assert fake.updates == []

    def test_duplicate_message_disables_once(self):
        fake = FakeBilling()
        p = payload(6.0, 5.0)
        assert main.handle(p, PROJECT, fake, dry_run=False) == "disabled"
        assert main.handle(p, PROJECT, fake, dry_run=False) == "already-disabled"
        assert fake.updates == [f"projects/{PROJECT}"]

    def test_dry_run_reads_but_never_writes(self):
        fake = FakeBilling()
        assert main.handle(payload(6.0, 5.0), PROJECT, fake, dry_run=True) == "dry-run"
        assert fake.gets == [f"projects/{PROJECT}"]
        assert fake.updates == []
        assert fake.enabled is True

    def test_no_project_configured_makes_no_api_calls(self):
        fake = FakeBilling()
        assert main.handle(payload(6.0, 5.0), "", fake, dry_run=False) == "under-budget"
        assert fake.gets == [] and fake.updates == []


# ---------------------------------------------------------------------------
# dry_run_enabled: anything but an explicit "false" keeps the switch safe
# ---------------------------------------------------------------------------


class TestDryRunFlag:
    @pytest.mark.parametrize("value", [None, "", "true", "TRUE", "1", "yes", "flase"])
    def test_defaults_to_dry_run(self, value):
        assert main.dry_run_enabled(value) is True

    @pytest.mark.parametrize("value", ["false", "FALSE", " False ", "0", "no"])
    def test_explicit_false_arms_the_switch(self, value):
        assert main.dry_run_enabled(value) is False
