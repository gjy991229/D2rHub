import copy
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('publisher',Path(__file__).with_name('publish-downloads.py'))
publisher=importlib.util.module_from_spec(spec);spec.loader.exec_module(publisher)

class FakePlatform:
    stores={}; uploads=[]; fail_gitee=False
    def __init__(self,name,repo,token):self.name=name;self.repo=repo;self.base='https://'+name;self.stores.setdefault(name,{})
    def release(self,tag,create=True,source_commit=None):
        if self.name=='gitee' and self.fail_gitee:raise RuntimeError('mirror offline')
        store=self.stores[self.name]
        if tag not in store and create:store[tag]={'id':tag,'tag_name':tag,'name':tag,'body':publisher.PENDING_RELEASE_BODY,'files':{}}
        return store.get(tag)
    def assets(self,release):return list(release['files'].values())
    def upload(self,release,path):
        self.uploads.append((self.name,Path(path).name));data=Path(path).read_bytes();url=f"{self.base}/{release['id']}/{Path(path).name}"
        item={'name':Path(path).name,'size':len(data),'browser_download_url':url,'data':data};release['files'][Path(path).name]=item;return item
    def publish_body(self,release,body):release['body']=body

def anonymous_json(url):
    platform=url.split('/')[2]
    if '/releases/tags/' in url:return FakePlatform.stores[platform][url.rsplit('/',1)[-1]]
    _,_,_,tag,name=url.split('/',4)
    return json.loads(FakePlatform.stores[platform][tag]['files'][name]['data'])

class PublishingTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.root=Path(self.temp.name);self.file=self.root/'Hub-1.0.0-setup.exe';self.file.write_bytes(b'stable bytes')
        FakePlatform.stores={};FakePlatform.uploads=[];FakePlatform.fail_gitee=False
        self.spec={'kind':'software','product':'D2RHub','platform':'windows-x86_64','assets':[{'id':'hub','version':'1.0.0','file':str(self.file),'release_tag':'v1.0.0','source_commit':'a'*40}]}
        self.patches=[patch.object(publisher,'Platform',FakePlatform),patch.object(publisher,'credentials',return_value=({'github_repo':'a/b','gitee_repo':'a/b'},'not-a-real-token')),patch.object(publisher,'anonymous_verify',return_value=True),patch.object(publisher,'anonymous_json',side_effect=anonymous_json),patch.object(publisher,'windows_file_version',return_value='1.0.0')]
        for p in self.patches:p.start()
    def tearDown(self):
        for p in self.patches:p.stop()
        self.temp.cleanup()
    def publish(self,revision):return publisher.publish(self.spec,revision,self.root/'out',self.root/'config')
    def test_repeat_skips_binaries_and_same_version_different_content_is_rejected(self):
        self.publish(1);self.publish(1)
        self.assertEqual(sum(name==self.file.name for _,name in FakePlatform.uploads),2)
        self.file.write_bytes(b'different bytes');before=copy.deepcopy(FakePlatform.stores)
        with self.assertRaises(RuntimeError):self.publish(2)
        self.assertEqual(before,FakePlatform.stores)
    def test_mirror_failure_keeps_github_published_and_retry_uploads_only_missing_binary(self):
        FakePlatform.fail_gitee=True;first=self.publish(1);self.assertEqual([m['platform'] for m in first['assets'][0]['mirrors']],['github'])
        FakePlatform.fail_gitee=False;second=self.publish(2)
        self.assertEqual(len(second['assets'][0]['mirrors']),2)
        self.assertEqual(sum(name==self.file.name for _,name in FakePlatform.uploads),2)
    def test_timeout_on_both_preflight_reads_never_permits_a_downgrade(self):
        self.publish(1)
        self.spec['assets'][0].update(version='0.9.9', release_tag='v0.9.9')
        publisher.windows_file_version.return_value = '0.9.9'
        before = copy.deepcopy(FakePlatform.stores)
        seen = set()
        release = FakePlatform.release
        def timeout_once(platform, tag, create=True, source_commit=None):
            if tag == 'hub-update-index-v2' and platform.name not in seen:
                seen.add(platform.name)
                raise TimeoutError('transient')
            return release(platform, tag, create, source_commit)
        with patch.object(FakePlatform, 'release', timeout_once):
            with self.assertRaisesRegex(RuntimeError, 'No readable update index'):
                self.publish(2)
        self.assertEqual(seen, {'github', 'gitee'})
        self.assertEqual(FakePlatform.stores, before)

    def test_invalid_index_is_skipped_and_other_mirror_can_still_publish(self):
        self.publish(1)
        tag = 'hub-update-index-v2'
        bad = FakePlatform.stores['gitee'][tag]
        for revision, body in enumerate(('broken', '{}', 'null',
                                        '{"schema":2,"kind":"software","revision":1,"assets":[]}',
                                        '{"schema":2,"kind":"software","revision":1,"assets":[{"id":"hub"}]}'), 2):
            with self.subTest(body=body):
                bad['body'] = body
                before = copy.deepcopy(FakePlatform.stores['gitee'])
                manifest = self.publish(revision)
                self.assertEqual([m['platform'] for m in manifest['assets'][0]['mirrors']], ['github'])
                self.assertEqual(FakePlatform.stores['gitee'], before)
                report = json.loads((self.root / 'out/publish-report.json').read_bytes())
                self.assertEqual(report['published'], ['github'])
                self.assertIn('gitee: index preflight', report['problems'][0])

    def test_pending_index_created_by_interrupted_first_publish_can_resume(self):
        tag = 'hub-update-index-v2'
        FakePlatform('github', 'a/b', '').release(tag)
        first = self.publish(1)
        self.assertEqual(json.loads(FakePlatform.stores['github'][tag]['body']), first)

    def test_concurrent_update_during_snapshot_verification_is_preserved(self):
        initial = self.publish(1)
        tag = 'hub-update-index-v2'
        concurrent = copy.deepcopy(initial)
        concurrent['revision'] = 2
        concurrent['assets'][0]['version'] = '2.0.0'
        def update_during_verification(url, size, digest):
            if url.endswith('/software-v2-3.json'):
                FakePlatform.stores['github'][tag]['body'] = json.dumps(concurrent)
        publisher.anonymous_verify.side_effect = update_during_verification
        with self.assertRaisesRegex(RuntimeError, 'changed during publication'):
            self.publish(3)
        self.assertEqual(json.loads(FakePlatform.stores['github'][tag]['body']), concurrent)
        self.assertEqual(json.loads(FakePlatform.stores['gitee'][tag]['body']), initial)

    def test_older_revision_on_one_mirror_still_protects_a_higher_hub_version(self):
        initial = self.publish(1)
        tag = 'hub-update-index-v2'
        initial['revision'] = 0
        initial['assets'][0]['version'] = '2.0.0'
        FakePlatform.stores['gitee'][tag]['body'] = json.dumps(initial)
        before = copy.deepcopy(FakePlatform.stores)
        with self.assertRaisesRegex(RuntimeError, 'downgrade'):
            self.publish(2)
        self.assertEqual(FakePlatform.stores, before)

    def test_older_revision_cannot_advance_either_pointer(self):
        self.publish(5)
        with self.assertRaises(RuntimeError):self.publish(4)
    def test_higher_revision_cannot_publish_an_older_software_version(self):
        self.publish(1)
        self.spec['assets'][0]['version']='0.9.9';self.spec['assets'][0]['release_tag']='v0.9.9'
        with self.assertRaises(RuntimeError):self.publish(2)
    def test_mislabeled_installer_is_rejected_before_upload(self):
        self.spec['assets'][0]['version']='2.0.0'
        with self.assertRaises(RuntimeError):self.publish(1)
        self.assertEqual(FakePlatform.uploads,[])
    def test_only_known_hub_version_typo_can_cross_downgrade_guard(self):
        publisher.guard_asset({'version': '0.99.106'}, {'id': 'hub', 'version': '0.9.107'})
        for kind, previous, candidate in (
                ('hub', '0.99.106', '0.9.105'), ('hub', '0.99.107', '0.9.107'),
                ('processor', '0.99.106', '0.9.107'), ('hub', '0.9.107', '0.9.106')):
            with self.subTest(kind=kind, previous=previous, candidate=candidate):
                with self.assertRaisesRegex(RuntimeError, 'downgrade'):
                    publisher.guard_asset({'version': previous}, {'id': kind, 'version': candidate})
    def test_missing_source_is_rejected_before_upload(self):
        del self.spec['assets'][0]['source_commit']
        with self.assertRaises(publisher.SourceCommitMismatch):self.publish(1)
        self.assertEqual(FakePlatform.uploads,[])
    def test_wrong_source_tag_stops_both_mirrors_before_upload(self):
        with patch.object(FakePlatform,'release',side_effect=publisher.SourceCommitMismatch('wrong source')):
            with self.assertRaises(publisher.SourceCommitMismatch):self.publish(1)
        self.assertEqual(FakePlatform.uploads,[])
    def test_workflow_skips_identical_mods_even_with_new_generated_tag(self):
        self.spec={'kind':'resources','skip_unchanged':True,'assets':[
            {'id':name,'version':'1.0.0','file':str(self.file),'release_tag':'resources-1',
             'profile':name,'game_data_version':'93854'}
            for name in ('LiteHub','BoHub','NullHub')]}
        self.publish(1)
        first=list(FakePlatform.uploads)
        for asset in self.spec['assets']:
            if asset['id'] != 'processor':
                asset['version']='resources-2'
                asset['release_tag']='resources-2'
        manifest=self.publish(2)
        self.assertEqual(sum(name==self.file.name for _,name in first),
                         sum(name==self.file.name for _,name in FakePlatform.uploads))
        self.assertTrue(all(a['version']=='1.0.0' for a in manifest['assets']))
        self.assertNotIn('skip_unchanged',manifest)

    def test_compatibility_only_update_preserves_all_resource_identities(self):
        self.spec={'kind':'resources','hub_min':'0.9.104','hub_max_exclusive':'0.10.0','assets':[
            {'id':name,'version':'1.0.0','file':str(self.file),'release_tag':'resources-1'}
            for name in ('LiteHub','BoHub','NullHub')]}
        first=self.publish(1)
        before=list(FakePlatform.uploads)
        self.spec={'kind':'resources','hub_max_exclusive':'0.99.107','assets':[]}
        updated=self.publish(2)
        self.assertEqual(updated['assets'],first['assets'])
        self.assertEqual(updated['hub_min'],'0.9.104')
        self.assertEqual(updated['hub_max_exclusive'],'0.99.107')
        self.assertTrue(all(name=='resources-v2-2.json' for _,name in FakePlatform.uploads[len(before):]))
        for platform in ('github','gitee'):
            self.assertEqual(json.loads(FakePlatform.stores[platform]['mod-update-index-v2']['body']),updated)

    def test_compatibility_only_update_cannot_rewind_another_mirrors_assets(self):
        self.spec = {'kind': 'resources', 'assets': [
            {'id': name, 'version': '1.0.0', 'file': str(self.file), 'release_tag': 'resources-1'}
            for name in ('LiteHub', 'BoHub', 'NullHub')]}
        initial = self.publish(2)
        self.spec = {'kind': 'resources', 'assets': []}
        for change, message in [({'sequence': 10}, 'sequence downgrade'),
                                ({'sha256': '0' * 64}, 'different content')]:
            with self.subTest(change=change):
                previous = copy.deepcopy(initial)
                previous['revision'] = 1
                previous['assets'][0].update(change)
                FakePlatform.stores['gitee']['mod-update-index-v2']['body'] = json.dumps(previous)
                before = copy.deepcopy(FakePlatform.stores)
                with self.assertRaisesRegex(RuntimeError, message):
                    self.publish(3)
                self.assertEqual(FakePlatform.stores, before)

if __name__=='__main__':unittest.main()
