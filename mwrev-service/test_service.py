import sys
from pathlib import Path
from types import SimpleNamespace
from unittest import IsolatedAsyncioTestCase
from unittest.mock import AsyncMock, Mock, patch

for d in ("mwrev-publisher","mwrev-runner","mwrev-gateway"):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / d))
import service

class WorkerTest(IsolatedAsyncioTestCase):
    async def test_start_is_persisted_before_review_and_result(self):
        worker = service.Worker(AsyncMock(), SimpleNamespace(app_id=2, comments=True))
        head,base = "a"*40,"b"*40
        worker.store.claim.return_value = ("claim",(22,33,4,head,base))
        worker.store.reserve_start_comment.return_value = (None,)
        worker.store.remember_comment.return_value = True
        worker.store.finish.return_value = True
        api = Mock()
        api.get_pull.return_value = {"state":"open", "head":{"sha":head}, "base":{"sha":base},
                                     "labels":[{"name":"mwrev"}]}
        api.list_comments.return_value = []
        api.create_comment.return_value = 64
        worker.pull = Mock(return_value=("owner/repo","host-only",api))
        def review(*args):
            worker.store.remember_comment.assert_awaited_once_with(25,"claim",64)
            api.create_comment.assert_called_once()
            return {"findings":[]}
        worker.review = review
        self.assertEqual(await worker.execute(25), "completed")
        worker.store.finish.assert_awaited_once_with(25,"claim",{"state":"completed","review":{"findings":[]}})

    async def test_failure_records_scrubbed_error_summary(self):
        worker = service.Worker(AsyncMock(), SimpleNamespace(app_id=2, comments=False))
        worker.store.claim.return_value = ("claim",(22,33,4,"a"*40,"b"*40))
        worker.pull = Mock(side_effect=RuntimeError("token ghp_" + "x"*30 + " rejected"))
        with patch.object(service.traceback, "print_exc"):
            self.assertEqual(await worker.execute(25), "retry_pending")
        call = worker.store.release_attempt.await_args
        self.assertEqual(call.args[:2], (25, "claim"))
        summary = call.args[2]
        self.assertEqual(summary["type"], "RuntimeError")
        self.assertNotIn("ghp_", summary["message"])
        self.assertIn("[redacted]", summary["message"])

    async def test_removed_label_does_not_start_or_infer(self):
        worker = service.Worker(AsyncMock(), SimpleNamespace(app_id=2, comments=True))
        worker.store.claim.return_value = ("claim",(22,33,4,"a"*40,"b"*40))
        api = Mock()
        api.get_pull.return_value = {"state":"open", "labels":[{"name":"wrev"}]}
        worker.pull = Mock(return_value=("owner/repo","host-only",api))
        worker.review = Mock()
        self.assertEqual(await worker.execute(25), "cancelled")
        worker.review.assert_not_called()
        api.create_comment.assert_not_called()

    def test_clear_after_success_or_failed_review_for_current_revision_only(self):
        from comment import marker
        worker = service.Worker(None, SimpleNamespace(app_id=2, comments=True))
        head,base = "a"*40,"b"*40
        for outcome in ("completed","failed"):
            api = Mock()
            api.get_comment.return_value = {"id":64,"performed_via_github_app":{"id":2},
                                            "body":"started\n"+marker(25)}
            api.get_pull.return_value = {"state":"open", "head":{"sha":head},"base":{"sha":base},
                                         "labels":[{"name":"mwrev"}]}
            def clear(label):
                self.assertEqual(label, "mwrev")
                api.edit_comment.assert_called_once()
            api.clear_trigger.side_effect = clear
            worker.publish_terminal(api,25,head,base,64,{"state":outcome,"review":{"findings":[]}})
            api.clear_trigger.assert_called_once()
        api.reset_mock()
        api.get_pull.return_value["head"]["sha"]="c"*40
        worker.publish_terminal(api,25,head,base,64,{"state":"failed"})
        api.clear_trigger.assert_not_called()

    def test_failure_without_a_start_comment_still_clears_current_label(self):
        worker = service.Worker(None, SimpleNamespace(app_id=2, comments=True))
        head,base = "a"*40,"b"*40
        api = Mock()
        api.get_pull.return_value = {"state":"open","head":{"sha":head},"base":{"sha":base},
                                     "labels":[{"name":"mrev"}]}
        worker.publish_terminal(api,25,head,base,None,{"state":"failed"})
        api.clear_trigger.assert_called_once_with("mrev")
        api.edit_comment.assert_not_called()


    def test_rechecks_owner_before_fetching_pr(self):
        from github_app import AccountScope
        worker = service.Worker(None, SimpleNamespace(app_id=2, private_key="key",
                                                     allowed=AccountScope(7, "owner")))
        with (patch.object(service, "installation_token", return_value="scoped"),
              patch.object(service, "api") as api):
            api.return_value = {"id":11, "full_name":"unrelated/repo", "owner":{"login":"unrelated"}}
            with self.assertRaisesRegex(ValueError, "outside"):
                worker.pull(7,11,41)
            api.assert_called_once_with("GET", "/repositories/11", "scoped")

    def test_publish_persisted_findings_before_removing_label(self):
        from comment import marker
        worker = service.Worker(None, SimpleNamespace(app_id=2, comments=True))
        head, base = "a"*40, "b"*40
        api = Mock(repo="owner/repo")
        api.get_comment.return_value = {"performed_via_github_app":{"id":2},
                                        "body":"started\n"+marker(25)}
        api.get_pull.return_value = {"state":"open","head":{"sha":head},"base":{"sha":base},
                                     "labels":[{"name":"mrev"}]}
        payload = {"state":"completed","review":{"findings":[
            {"file":"src/lib.rs","start_line":4,"end_line":8,"message":"Persisted exact message"}
        ]}}
        worker.publish_terminal(api,25,head,base,64,payload)
        api.clear_trigger.assert_called_once_with("mrev")
        body = api.edit_comment.call_args.args[1]
        self.assertIn("Persisted exact message", body)
        self.assertIn(f"https://github.com/owner/repo/blob/{head}/src/lib.rs#L4-L8", body)
        self.assertLess([call[0] for call in api.mock_calls].index("edit_comment"),
                        [call[0] for call in api.mock_calls].index("clear_trigger"))
