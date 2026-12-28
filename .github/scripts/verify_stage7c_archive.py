import hashlib
import json
from pathlib import Path
import sys
from zipfile import ZipFile
from slint_payload import check_digest, zip_inventory

archive, expected_digest, lock_path = map(Path, (sys.argv[1], sys.argv[2], sys.argv[3]))
check_digest(archive, expected_digest.read_text().strip())
with ZipFile(archive) as z:
    zip_inventory(z, {'focuser-slint-test.exe', 'manifest.json'})
    m = json.loads(z.read('manifest.json').decode('utf-8-sig'))
    assert m['repository'] == 'Enderitos/Focuser-edited'
    assert m['source_sha'] == 'bab536ea874cea632512fa9a38f31ead39f528a7'
    assert m['workflow_sha'] == '4ddc03ccfd1d3e4ff8d01cbf9a1da08da3aff876'
    assert m['workflow_ref'] == 'Enderitos/Focuser-edited/.github/workflows/windows-slint-strict-runtime.yml@refs/heads/codex/slint-stage-7c-strict-runtime'
    assert m['run_id'] == '52227553052' and m['run_attempt'] == '1'
    assert m['target'] == 'x86_64-pc-windows-msvc'
    assert 'release: 1.100.1' in m['rustc'] and 'host: x86_64-pc-windows-msvc' in m['rustc']
    assert m['cargo_args'] == 'test --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint --bin focuser-ui --no-run --message-format=json'.split()
    assert m['cargo_incremental'] == '0'
    lock = lock_path.read_bytes().replace(b'\r\n', b'\n')
    assert m['cargo_lock_sha256'] in {hashlib.sha256(x).hexdigest() for x in (lock, lock.replace(b'\n', b'\r\n'))}
    assert m['executable']['name'] == 'focuser-slint-test.exe'
    with z.open('focuser-slint-test.exe') as exe:
        assert hashlib.file_digest(exe, 'sha256').hexdigest() == m['executable']['sha256']
    print(json.dumps(m, indent=2))
