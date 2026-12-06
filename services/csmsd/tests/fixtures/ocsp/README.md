# OCSP fixtures

`openssl ocsp` output for a test Sub-CA (`CN=Test MO Sub-CA 2`) and a contract
leaf with serial `4711`. The CA was thrown away after signing.

- `request.der`: `openssl ocsp -issuer ca.pem -sha256 -cert leaf.pem -no_nonce -reqout`
- `good.der`: the responder's `successful` answer, status `good`, valid 7 days.
