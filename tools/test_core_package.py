# SPDX-License-Identifier: MPL-2.0
import base64
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from core_package import read_core, sequence

class CorePackage(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Disposable fixture key stays only in Node's memory; no private key file.
        script = """
const c = require('node:crypto');
const pair = c.generateKeyPairSync('rsa', {modulusLength:3072});
const source = Buffer.from('return {host:1};\\n');
const manifest = Buffer.from('version=0.6.1\\nsequence=6001\\nplatform=phone-js\\nhost=1\\nsize='+source.length+'\\nsha256='+c.createHash('sha256').update(source).digest('hex')+'\\n');
const header=Buffer.alloc(16); header.write('NBTCORE1');header.writeUInt32BE(manifest.length,8);header.writeUInt32BE(384,12);
const signed=Buffer.concat([header,manifest]);
console.log(JSON.stringify({public:pair.publicKey.export({type:'spki',format:'pem'}),
 bytes:Buffer.concat([signed,c.sign('RSA-SHA256',signed,pair.privateKey),source]).toString('base64')}));
"""
        cls.fixture = json.loads(subprocess.check_output(['node','-e',script]))
    def test_reader_rejects_tampering_and_cross_format(self):
        with tempfile.TemporaryDirectory() as work:
            public = Path(work,'public.pem'); public.write_text(self.fixture['public'])
            target = Path(work,'core.nbtc'); good=base64.b64decode(self.fixture['bytes'])
            target.write_bytes(good)
            self.assertEqual(read_core(target, public), {'version':'0.6.1','sequence':6001,'host':1})
            for at in (0,8,12,16,len(good)-1):
                bad=bytearray(good);bad[at]^=1;target.write_bytes(bad)
                with self.assertRaises((ValueError,UnicodeError)):
                    read_core(target, public)
    def test_version_sequence_is_canonical(self):
        self.assertEqual(sequence('1.2.3'),1002003)
        for version in ('0.0.0','01.2.3','1.2.3-beta','1000.0.0'):
            with self.assertRaises(ValueError): sequence(version)
