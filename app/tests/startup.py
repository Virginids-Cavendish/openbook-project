"""Rust startup checks; all services and data are disposable."""
import argparse
import http.server
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import threading
from contract import ROOT, request, server, site_fixture, unused_port


def run(binary, data, *args):
    env={k:v for k,v in os.environ.items() if not k.startswith('OBL_')}
    env.update(OBL_DATA=str(data), OBL_WEB_DIR=str(ROOT/'app/web'))
    return subprocess.run([str(binary),*args],env=env,cwd=ROOT/'app',capture_output=True,text=True,timeout=15)


class OtherHTTP(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Type','text/html')
        self.end_headers()
        self.wfile.write(b'<title>OpenBook Project</title>')
    def log_message(self,*args): pass


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--rust-bin',type=Path,required=True)
    binary=parser.parse_args().rust_bin.resolve()
    expected=tomllib.loads((ROOT/"app/Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    with tempfile.TemporaryDirectory(prefix='openbook-startup-') as tmp:
        root=Path(tmp)
        untouched=root/'untouched'
        version=run(binary,untouched,'--version')
        assert version.returncode==0 and expected in version.stdout and not untouched.exists()
        print('PASS native version without touching data')
        with http.server.HTTPServer(('127.0.0.1',0),OtherHTTP) as old:
            thread=threading.Thread(target=old.serve_forever,daemon=True);thread.start()
            try:
                refused=run(binary,untouched,'serve','--site-only','--host','127.0.0.1','--port',str(old.server_port),'--open')
                assert refused.returncode!=0 and not untouched.exists(), (refused.stdout,refused.stderr)
                assert '端口' in refused.stderr
            finally:
                old.shutdown();thread.join()
        print('PASS occupied port does not launch another service or touch data')
        data=site_fixture(root)
        with server(root,data,binary) as port:
            status,headers,_=request(port,'/api/books')
            assert status==200 and headers['x-openbook-backend']=='rust'
            assert headers['x-openbook-version']==expected
            denied=run(binary,data,'serve','--site-only','--host','127.0.0.1','--port',str(unused_port()))
            assert denied.returncode!=0 and '数据目录' in denied.stderr, (denied.stdout,denied.stderr)
        with server(root,data,binary) as port:
            assert request(port,'/api/books')[0]==200
        print('PASS exclusive site-data lock, Rust identity headers, restart releases lock')

if __name__=='__main__': main()
