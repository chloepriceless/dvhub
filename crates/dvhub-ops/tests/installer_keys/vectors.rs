//! Von Node 22 (OpenSSL 3.6) erzeugte Vektoren: Zertifikat, Signatur über PAYLOAD und was `crypto.verify(null, …)` dazu sagt.
//! Erzeugt mit /private/tmp/…/inst/gen.mjs; die Schlüssel sind Wegwerf-Schlüssel nur für diese Tests.

pub const PAYLOAD: &str = "dvhub-installer-v1\nappliance-key-01\n0123456789abcdef\nTESTCHALLENGE-abc_123";

pub struct Vec1 {
    pub name: &'static str,
    pub key_type: &'static str,
    pub cert_pem: &'static str,
    /// Base64-Signatur, wie sie Node als gültig prüft (Standard-Digest SHA-256, DER bei EC).
    pub sig_ok: &'static str,
    /// Weitere Signaturen, die Node ablehnt (Beschriftung, Base64).
    pub sig_bad: &'static [(&'static str, &'static str)],
}

pub const ALL: &[Vec1] = &[
    Vec1 {
        name: "rsa512",
        key_type: "rsa",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIBXDCCAQagAwIBAgIUDzd3ROj9qoqKuCZ33BM0j6T5aJkwDQYJKoZIhvcNAQEL\nBQAwEjEQMA4GA1UEAwwHd2VhazUxMjAgFw0yNjEyMTMxMTM5MTBaGA8yMTI2MTEx\nOTExMzkxMFowEjEQMA4GA1UEAwwHd2VhazUxMjBcMA0GCSqGSIb3DQEBAQUAA0sA\nMEgCQQDiDY6n5/HVGQnlKPfw1kS57OxcJDwFc7+o85dqjFQsubMG9VbG3lB9+g/d\ngjtkBsfsUpAUOs5SBbGQ8hQPtfPvAgMBAAGjMjAwMB0GA1UdDgQWBBTmbY3sE508\n818xEIOvYyjHbEqUBzAPBgNVHRMBAf8EBTADAQH/MA0GCSqGSIb3DQEBCwUAA0EA\nq1IushwEVCY+AHlluZzjb39L6Mdmp+cP0JdHh8VNBBBoDaVZsX4UJ5hLY7kD6gAE\nLZCxQAzmRwkOmTHAND+BfQ==\n-----END CERTIFICATE-----\n",
        sig_ok: "M2JegQOkv3PjYM2l6DYAB8gDFrU+7J7xMlQt23y7Fj2dQ+sN5tPXRW6ewG0nK9iGYtZRFPjfn8Df0+SRAI40dQ==",
        sig_bad: &[
            ("sha1", "4KCMD5j9BuTS/+vbcny9ZSCIqY+nKNefhaiJcVeJ6vblcEe/jc0Q4lyEojcmR1jEYH8EcBUtoXnarYvBfhIXgQ=="),
            ("pss", "aijUgr+7yOI52PXOTitSYFhk/zLaqDOoNNeb+SgBwXwGlqSiL4ex/3/FDT09tQCS8MV/KQlMoGSEoJvvbp09NA=="),
        ],
    },
    Vec1 {
        name: "rsa1024",
        key_type: "rsa",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIB8zCCAVygAwIBAgIUDjM3N2bqTz7CrHP4U1gkEDmp0KIwDQYJKoZIhvcNAQEL\nBQAwGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhMTAyNDAgFw0yNjEyMTMxMTM4NTNa\nGA8yMTI2MTExOTExMzg1M1owGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhMTAyNDCB\nnzANBgkqhkiG9w0BAQEFAAOBjQAwgYkCgYEAm7DeTb1qXMQ5MS2pHfhjlN1Y+j11\nVyvh7sz2hTJ7m2lqFB8qbGQVf1wp7kjF2tyq+FsSCQ/nc1+US+/mNP/nu38wm4GB\nPs/Pi/ghqLO+iXZHX0nKbICz8ejHanFUae5O0CNG0q24hDdbc+zAoU5bHgy/WtNJ\nmz9bf6Wv8zAq97MCAwEAAaMyMDAwHQYDVR0OBBYEFIn0bIPXm/Z8NQ/vT8izZZvp\nRdp3MA8GA1UdEwEB/wQFMAMBAf8wDQYJKoZIhvcNAQELBQADgYEAXNtftE234/63\n5q1dlqKNmppYOm5Bfl//TKkE0ZvZmewkqIUnWds0pYN7/WsJOecYXSg66tMOb31a\nr30I2P5GRIsCfN37zEwet3MaZhCsrgaYBraM9LRy6BerlR1Xh6egjHrOeJWcfHPg\nNdyMom+5N0jMWJg39YYxgNK6/gILvkI=\n-----END CERTIFICATE-----\n",
        sig_ok: "kQR3uFYGhPgxDTY/Xbq7xgNq7trZ+x+g5VJIgJ9lSTRbwpD09ZPrynxjej9JAA81H+NpKk17GnYbA+xzWMj0jEuhbVZKNaFQ1bpmDB1S7RZpzu4B435rfi/WmkGywr4aFCyMdGbJhuwdcG1etBxBV6fMo2T/4EiAHG+1bUbNy5o=",
        sig_bad: &[
            (
                "sha1",
                "MwWKAXUGwo+co6XoZT5OjkvlPwl6PEal7DiY09r60issqhT7/XGl1uVH1EI/EtUcczKEqtGyjfNJwWAW3KRIICnLhP/TzjL9TTP8nC5zzOPZx5UFYWp6LhyzKBTHm6PMVE0Npyq5i5U193q4l+dcb4R68cVbLYfdQ2zqtvk/ors=",
            ),
            (
                "sha512",
                "R/14pXLk28HKhxSR36s0Dcn2pIzaUs5hU4330wQXdYnsR+xcl6rjJ9sgUr7mvDiAxtKQwhtqEEjGAemV/YdOA2b6T+Yw37nkUvaEtZMUMIDsh/V90AK091g69eNlg57HbN5UR8jahg9ORQznSr17WFf1PNO613hPayDrs6PegC8=",
            ),
            (
                "pss",
                "D9aK7qaQuJegG61udAvOlMQXjbxS6BBoHT7XaSt9CaTv3bpsjFPQDUTIEujlSYEMBS4Yd++WXI2miRr1Ea6aWg6URcKoAKRVTswLlXpDGtrBS/I7MmddSbMZMZBY8VKYdX0wGTRDHCeL2g9ASJlhZ72GUaZhpEEfOhNVd/klpk8=",
            ),
        ],
    },
    Vec1 {
        name: "rsa2048",
        key_type: "rsa",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIC+DCCAeCgAwIBAgIUWdhfaIrl7oW2nEj5osGjXAX/EikwDQYJKoZIhvcNAQEL\nBQAwGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhMjA0ODAgFw0yNjEyMTMxMTM4NTNa\nGA8yMTI2MTExOTExMzg1M1owGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhMjA0ODCC\nASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAKRmp7jde0R2GFQq4JuUaJFA\ntMsJs7NSaEwJiR8W5xecbsUL2YSYjuO0S/FD+DUPf45xgykWgvj5T6VBjX+k6KC3\nixr42pskGGCy1gSwXVkQk4isoVLI/jejWkEFgpCUhIg84J7g/odDohg1dZdS451K\ncnLpm6GSgU63QA+JMjJt9Qfy1df695d3Af5GP+w3I6GG7dyLwoKoGgNFW5TQfTrG\nzRsD0QBCdaM+7qBL+x78iNsKc5ISwkmDF8h3UyzV6EHK8vE0w8Wan4qAQw3d90mS\n08pRT/f59x+2r05CIspRn34MwCQedJJJthTaqqAtkd0v2m0aF71v8RXN2UJ7hDcC\nAwEAAaMyMDAwHQYDVR0OBBYEFOXrYrsQFb+wXwFzRV0832vOy9jeMA8GA1UdEwEB\n/wQFMAMBAf8wDQYJKoZIhvcNAQELBQADggEBADZJdKQ7hMNyGC4rEblQJHz96kzS\nEjlUc9Rd7DxZ0vncA3MoVWO944ZT1b47kBgwXVL1Jnze9AEjOJ/W6oBGvWlpX4pD\nHmCouoY58yznzPmmArXubfDBFnDBWxWoD27RdvralQIkyslvavRVv9e5/t+69x0e\nIq/uMc/B/6FoK4utXsb1lP1y1tdu4fPF71h6jcudLDoveLd9ytod00X/jcuL3VNB\ncO1ZXbQz/No07G7be/UrUwvb7Y0l8QdmleqEtRn0kNsv69ln1Crw/KIRbj17ELNI\nYV96lSXs9k5nqD3KAUSuxdgcPbcxsvmtWXf/+3+33Xv424dELY+KOZXHSXo=\n-----END CERTIFICATE-----\n",
        sig_ok: "mTeCJFXlID4tSdi8CzlxuXMLioamjgfV1//TkIuxKZTtEv7esX3wQF4lLq9iRrGGp6WwI/CTK/kxlxaZIvvNRjqJe8UHSUp7NQd0miNM7+ZUrhWxz/9G1xJFDfIg1pw2+StiReALRoh/zPNxwwpHN/mLS3WUkpH5j6VzHvky4oA5j/hu7dpOHAU3m/TVNyp1WRoMiGlZ6sreJMpY6uURhr2QrDmuzIVLBYJVwFDUxZiOAsXdJTvi4CZt1KC7krxd3vQiy94g7Bn545YdXEDpEvX9Dx4yeC8jhV1dsCYCHhF2dXCI26DAzbDt0XV5Qt9QdbqeKg8uYV56MvFLqYfcEA==",
        sig_bad: &[
            (
                "sha1",
                "a7bvYhAxgcHOJPrQ+P5tuUoASFa0a8b0wvv+eUF13VWnrPlu6MachmffeQgqbs5U3GR6cVOH3dB1vpO2hvZpqwN2jXVhauKUm5OPMTN5iF7uSpAgTeTx3U8qNXzSsN1knka83vZFb72PzwZl5LDC24lb9i452SAqTLPpawFrai3vRL5MI+ZbI8TTiYkGszQBPWkWpn7zdnxq3GmE09ie8jsFe4ch3BugIqn2PB5iUglQ48HywifRV5WbjFUjZgJNGfjDSfDATXXpiVnEifrfIwz7LJU0+IxNP9jw8KR6eb7LdQokjPy66AUTqCq+8O8Vkmf5jxMpHyi8Xv2mxqlnQA==",
            ),
            (
                "sha512",
                "WXCAQnPxB5ZM29dsgxpHy8+hVAANtMrvZtyvAQyx5XeYxhRavgrFwU1gKYwSQzvD54pyF5gJhiqs4RQ0XCHnLhYBprHiuNj6Ja78h+pZQHYP2DQIc97D3aSffJ5a2xio2WaPVk7y473Ra6kEVV6YiNqhyuqFapL4nageCIitGrG6wCuY9qDlXYeKyW5sh53Sgtkds+2RrrjWQqQO/4gZ+Ch2wdBXWGAIhoaUkPbX+dkhtZrIVlWPU6/VbJ8tGYFTd/pta7M+xdR1DF+nG3A3/jQNesxrgSMmiuva0uD5Ll2z/JFULKUuZtevgQFmtWjKJhiLCyEWoddJrxHPnbP3XA==",
            ),
            (
                "pss",
                "iPNNVKrPzX7BVYvQuwMxQGkSMd3lVXh1oPq0gaRYtFzYf9p61a0cuqkE2BbJj5Kitebn+7Dq32E9zC/un/RPzrCSIu189lvdHtk3zVPEJA9wITZlcyAGJJneN8i4Fk6z4zNt2xEXTHhbHljhPSbt8wQXK6EVuB9bhPUoy+6mUXE6kbZSLq438/qLFb/8koQc1SC8QQUBSj72ipmtv2IGWnuCVzwv+aCzaIW6PBdyNS6u/IstozQ7gfWVxFKCqJDoU6qF9HpMM5fw/zNuuTBgrzI+/Wrv+H0CVVIn0/D0Mkt3KrguhJSobkrtaiCQ/mWHAu5GxL02NFcMz3OLQUdSsQ==",
            ),
        ],
    },
    Vec1 {
        name: "rsa4096",
        key_type: "rsa",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIE+DCCAuCgAwIBAgIUJM7D7DXPFjSy9EehSdj7gnsaYtUwDQYJKoZIhvcNAQEL\nBQAwGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhNDA5NjAgFw0yNjEyMTMxMTM4NTRa\nGA8yMTI2MTExOTExMzg1NFowGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhNDA5NjCC\nAiIwDQYJKoZIhvcNAQEBBQADggIPADCCAgoCggIBANSQrQdK6kqbwTqhRUvBnaoi\nlnHhNxaUn5KjNkW7JrsN9imzaagaLHKMuRO1FPaGkWhru6tiz5npq+clJ+90Ot9j\n39axxVAoSrw8JgcxIWanCTzooXlhSJfyjKUBKGaBmHbTbqj8kTk2FxDj2YVjbAzt\nnc93NymRGcryZxjc56n1qqnuY3yfdE9lcOdJaal7UkJliHLNE70qkJ/zjlgFWWiw\nLsZ3/Br0A4y0xgtFpWJishfdLjhisuZFNeorO33eJjCHfHOewG8DuXzL5RHSppge\nKpMtm76r/qPuz9oZkPJ+NLR1wLBP2u3QlKhMiZ5qfLuLkh9ZehSozKTcL6af6jaw\nHBISFbdNAOS+XwgON4Uyh9WNP7ooZgBYfFdQfh3wEcR0fTwhmhvp1dpHBz9ahyIv\n8akJb9H83z3nCbrf2SGDW+s+wVBPhKwz8eZ67sorrN8a5ebACM23Gwkklo+r/5VS\nlbNdHOBwg8HbKNJh1Op7AtDCRjgmqzqQETjvGaYqzgLqGiG6WawD2f5Blap95srw\n/2ZzjlV8GsFq1fbz3QzddEW5zI2vSLg4pHzmFEMFb9HVUEvwVwZerHzR9Ibu1vVn\nC5lZvGOKcgDWbrSfiWXmT7UT34NXVV8ooEGvP8aB294dwj1n7pGPn7jHavbIOd24\nM49fCKzaPaFRf0tAL4YLAgMBAAGjMjAwMB0GA1UdDgQWBBT922wrBpr9Co1C3iq/\n32oh2obqhDAPBgNVHRMBAf8EBTADAQH/MA0GCSqGSIb3DQEBCwUAA4ICAQBv4RUu\nRTnah9c6f/HyFVwwhPBBU+5Ikqdorw8YD+ci6b+j7vNtKU7kWEfHMEIZfgN/Rg/0\n7nbybT/r29+V/OY8qLZ2gKmuvqUrFPakXrrevbJyq6Dqs9OBKyN++GguxuIhmfnZ\noBdkUx0ut52TA0BKwcbCIXy/yM/DagQ5171dBbC+PeYdqq8YJt0cvWxLU6eSkPEa\nfJ1FZ7YqWD2YfX8X0n+5HAqwh3ynu46OOaMvUATYcDp7F6uZHFCRqmqh2mS8i4Js\nb0YYa3jqFl78UksdqzCEBOS8ygI5sNVOsxlb4SY6uFITbeP4NznDm67KZWE7eDZ2\nPRa07a5o2JB4ru6CzmbZxVWYNcPSLvL985OfERJB2GzawwjhBrXBV9YJ12N/38Zy\nxz8Yl9yWZGXFdelyOfUb2rKeAzB1DoCggiMyJHEp94MX9ggnKXZih9dt1u/92dFJ\nf2+rZ602mwGrrc6zVtkd8gZBqsdfEJ6OT7c9Htzx3gVrt1qVrhBVOqBawKhlHkbs\n6ZxGcghOVnpRpv+u7tmCRKEU60+YJKgvicWzwTz7exsIjDHCk76E1cNJml6z4zuM\nJbm03HoraMovDldMw3ZBJImCK0V0A/HNPAnTcEB37HdSazF7WntWNImvHoKMby8T\n5vQmpqq7/jIFpoThyWZuTguLIglPbJJWfa3Xsg==\n-----END CERTIFICATE-----\n",
        sig_ok: "x231WVQ5JrVCX9X2HVJiGmiP05egKwIhVqazt76RKfIPnwCMye7bF9zV3UIHEYSULyg52TF4uy/5HMYuxno3jEoF5KEtmXbBmIqgwtH559Ol86cthXH+xkX+NY7KDOEKZ+bctmxku8kX3ag1nli/gz/Sw1IB/5OL5a2eiZdOhWodFzmxf3XdybHLskqG0G7hsIpUXLuiAdOrq9Lyh8uKI9O5xvBE0ifigeQEPbChQGqhomfg80mwLm0V8DlY6joAON+STutunc1WOyhMl3Ns/ZtF66HZebZccz2zPl6W00y/RA1AinX8iMPUUcNdWc7+JGB4Yblnor5JGNA3nTZGhv/d/ZAjV5PebsOiFI1tbPmnhv8VDtqZa/a5yhEP84/L10JwYLy/DjJ5yGHsFZ7Yyx2If6Qs86xhOI2odxbUlcwasNDtrnqkve+zLm7pFHqP2YZmr5K3JweqpdOr5p632pfjcNGkHN5r0Wuc3dR4VO5lDn9ilwVVFzLaD/eTD9ycTD8edZ+n3dFLvq+Leb7ZiLqp9rtirFlvjUwSF0iTnzkyQzHG0IGOn5pw9lEk0Qdq661vbAh5R4P0W641phb8ZOXm8D2PrjqymBICIibMMXS8TCOa7BWD9ypdlzfM1KhsrqDDIE49cdio/poZ++6ePOCXydD/Oe4ALuv+dhdt9Kg=",
        sig_bad: &[
            (
                "sha1",
                "L3ojPAykl3kfHIazvBMGpzjJVmkmeVFkd3H7Ix3/6+HxmJAafWVqq/31/AJcHpwIaOB/RL4jiArGxKSl+1DqnsGdhQ770o0uZ9etW2nzssPWP9yBVGdksR7GRa9m/IloMngti2v6hQYHt5l/L6aovmMW6TCdg2uDBWk61GK/Uwn4/jp4LgD/drbpDUZQzp3CKbHNl+hCgzYyKNoQ92ULl7AVnRI+EHUXbNB5zYrODcebttFMDo7F3s0yVpNQWs8irrl2Q523ma8B+0jtJgOFPrl98cxBSM+SIP7qVU7bB1soJvp4dNMySYd2e0659mqBdXbBhCvcSx1kZKhe3RHZrjwD9VCfDwlyXT1D22C5jMC+7jkQn3N7RTpM8znymtJhvPSqyFMATaghb1KfXHyZA3+5vP7oxim6w9PRYglDjjp3GY+2BthYs2akKVCTt7AYrRgIvfMSwshHjSP9F408GxCh+IuNS2TrbAwHyWDV2eclajbMiMgah4rvSGnx6ZiOq6NL94HXHnjo/4EekrOlHQV/i7hThNpiUea3HYe0J4LxNRkGwICCwpDG9ytyNPPl91hOaDwEJuBvM3BSc2aoBClIcjznylZ9wwyWwnoDZ6oxg1Rn9swtWOMXTm4F4fMf1flFBGma8IBi9m/xsiDpUkkLD7fNN52nhrmtZwdmZL8=",
            ),
            (
                "sha512",
                "MFjiuLGiD1GZTUzU2bke7v+n5XTU2DBxTE45d9DpPe6U6SK+qPh5z312veNntH3QSixx1v14aSdaPrulQTnYvV5/NVoxc6QNAsE2YJ20YM72GgIOUr0w1Om+6J+zQQar5j6gkLQQhsKGL9Fi2rHc/6RSsksvyWVE1Z9kN5S6l1kW5pc0WTwFnT4SRJBYrQavPTbAJgTqPm0AHNlkLQfLlsTEgke0wdAHu6DjaclOEaFuq2eKtC0/cegMsJ0DEM1lepFn0UnYB8ACZz8nY+fRdt9DjH4F6CUQks077Si4GOxeuBbX2oQ6PPtnmKWpYjLf1uxCeTWV0wlqjjbF5/ZuOZkaBHnl1rKNgNtKvY/9pT4SipxsxrYq9fSMCoNgQslwGv2G76HAZrV627NRFvmzyxWd539R4WH4WEOX2ymdcSd6OHyg46uDOO6t5sh3PdCeQbDAgEZc/w7ZABsQ48INQX6SnV6RG1AJx82Vnck6nI0I4uIT/GywpX6YPtG/XaaMS2GOmcuDGYQMWMxBlyzOla9kFtb6jKHPfuKWEvJIBwDg4T6uQn8ze/OE5JspXP/xW7ww3qF2t6dOITfhLF4L/udNUWNKMtgbwEQ0/5aS37F24lKnGFDc8lJUKQxtrYyCmx9L1EQUj8gEaG4ebBIAyUosTZDWs212W3JU9GTzrVU=",
            ),
            (
                "pss",
                "oCOUwgpdCu1qu9ow6/j0MKW978SrTtlWYoOESJ2FfZeDUH1Jw1ZlvHhh9YnWfj3VC93pI9QfS4fGWnBcl7Fz2Ss0qDBsClGbNc+i5Gx0cZ7FKlSANwkYwXgjG5YV38FBZlR4ALWhf/gWAnlJ48myY2PM528I0ojel3icsHeUmEkudDeXoqD8Ze/aPhnVT2Cls1U4sp7e2FE6b1qzG4B/zgI99wEBAZqQqsCorwr2FMy9UURKFQJRH8EZyEwNKNzzFsXfkNg7hsqf3zRO5q1ZiaaWVacUhRAjyT1YOwMFX9edzKXCybXksMJBxdtHN/a5nXEr8yxRKTdogVFPBd/LGZ28b4599NyX1nfzdblc4k1OI15LBqtA+vQlREjsFKKn+STXhdDJR8JcFOxZgTNtxQh+HYcMALu1E6MdisU21BBsIlik5rmiEubKoSiWLfJR7Z+OHOoXdMl1T6WBwUfjsFCbRCfbm9QS3rogWp5VcyA//6qUZennrYypoPJdjqUpfPYf1P7KDt3ZAwzMWG4pOF8xLkOJ2XD4Zz28tlY+pMErUTu8GFw6zt5msnvOdbzpn7Frw4Dm7/d36fpPDqu8gtDh3LWkF0Pg9qmxQV+qI6FEWubbsIbhcOFr0tBYmrSc+ojRHQ5F078I0dvLajH7s1j96tXHwlx8qjFl3c3Fr40=",
            ),
        ],
    },
    Vec1 {
        name: "ec256",
        key_type: "ec",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIBZzCCAQ6gAwIBAgIUfaCqu6Pee+5e945N4hP2W9l17UQwCgYIKoZIzj0EAwIw\nGTEXMBUGA1UEAwwOQW5iaWV0ZXIgZWMyNTYwIBcNMjYxMjEzMTEzODUzWhgPMjEy\nNjExMTkxMTM4NTNaMBkxFzAVBgNVBAMMDkFuYmlldGVyIGVjMjU2MFkwEwYHKoZI\nzj0CAQYIKoZIzj0DAQcDQgAENiBrIp1CJP/THz8jdDr1YaN83UtQRLd/hZcmIn2r\nJmkY8y7cdZm/+djI6+njhzL5SMLAN4ijpRZNtD05QyYsRqMyMDAwHQYDVR0OBBYE\nFErXWupfhZuDxS70llDqlGz9Ixa9MA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0E\nAwIDRwAwRAIgL83potjWcGcSzXSTD4d2+feOe215hcQDMzErxpVpONQCIC36JuY5\nnCs7ShGbG2z72J/hUMHk4lrTZ/YbgiTpQF6z\n-----END CERTIFICATE-----\n",
        sig_ok: "MEYCIQD0u2j1qBoyrjn/jpC8QkBHdYz8g9pYpesP8MAYyVCnIQIhAOBSIWDidjq/F3skMGm/Y/YAliTUtggdaogq2s0kCOyj",
        sig_bad: &[
            ("sha384", "MEUCIQD3z9tBrbgBfFs1Lq2j3Kr//USYrduN0n2su/UUHyz7AAIgTqln+QraCWfBGML4DmLs89ugI4Uo7oxmuWHcM+/YMOE="),
            ("p1363", "DIiW/b5MRJewnj2pKS4+851hdCNzP8jpNdeyXFKGJSWiJWs2EBT7mvg52ZA4GAAscQdwptdTg7mMBV5F5sp4zw=="),
        ],
    },
    Vec1 {
        name: "ec384",
        key_type: "ec",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIBpjCCASugAwIBAgIUGu7yIvkw7kB9HOQtwyo2P51/KcIwCgYIKoZIzj0EAwIw\nGTEXMBUGA1UEAwwOQW5iaWV0ZXIgZWMzODQwIBcNMjYxMjEzMTEzODUzWhgPMjEy\nNjExMTkxMTM4NTNaMBkxFzAVBgNVBAMMDkFuYmlldGVyIGVjMzg0MHYwEAYHKoZI\nzj0CAQYFK4EEACIDYgAEOkwwqoJexUsvTGtsHXPSbupG6gGFWhXi6ufpEf7HJQdg\n/sNfpsIq1QSofjyFjZIEsrAKrU8lX9zu7pGgTkjFcphzwpYdOsZ5YsZ/xAHy5oyw\nvJHovto8hJUSAG7sxeiTozIwMDAdBgNVHQ4EFgQU2+iszL0rXG7hcy3fqBTKOazO\nDsUwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNpADBmAjEAlepKwFjp2NSa\nn37iN8Wxit+oeKaSxeHK0dvLbPH6wQu/Hf9YmxWNHuLewk2DUGAxAjEAwnnKZ8wS\nd990mEXoHZEAQtTSYIBjK17IaD7SzifJBGwoI8NNlB5gyVp7ZVGeZVIL\n-----END CERTIFICATE-----\n",
        sig_ok: "MGYCMQC9HkEbS7AY+xIPoDeuONQq71S+ODY/OKBh0clKYKcAirMFqPm5AQ2ufdjDfnrbLxwCMQD8FCCngE3Epw5RlhZteMTpx/CFw4+n/Ta/tqMcLASdo+GNz4L61Jsgy6LeJ1fSMkE=",
        sig_bad: &[
            (
                "sha384",
                "MGQCMHqzeQkQjEdL3qmYXbuzacJ+7RyyBikXeIOn5j/ZOMkW16nAxG2Us8QDJjXSZMpT+QIwaVAcAgVHjy6uoGIAsPZgl3KG+TRahFLFkUS/VsPddBNfl9HAW9fjKEeugIXQF4FQ",
            ),
            (
                "p1363",
                "IWcUOBRaqp4h9/kx21nD2ektKomVj2mlldbYdyqQpjnQwP2heWh4VPerkKU+0i3xVOyjxO1Fin0H80vutkLUjF5kTpuVnqe4aI2/tdIJu05TvC5jrhI7KYbnf3KRqut5",
            ),
        ],
    },
    Vec1 {
        name: "ec521",
        key_type: "ec",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIB8DCCAVGgAwIBAgIUEoZUx7Zq2CNeUk10dCe8uXNS29wwCgYIKoZIzj0EAwIw\nGTEXMBUGA1UEAwwOQW5iaWV0ZXIgZWM1MjEwIBcNMjYxMjEzMTEzODUzWhgPMjEy\nNjExMTkxMTM4NTNaMBkxFzAVBgNVBAMMDkFuYmlldGVyIGVjNTIxMIGbMBAGByqG\nSM49AgEGBSuBBAAjA4GGAAQAu66cWG/FVoJag4E4CDyS82SvVBCjdLEvrE0gWZEV\nCxggIql1PZk2jjvv5DCq065t3n3W7dyCC5aOe5YhMgyREDUAHB5tE3T6b3OrlL4G\nfBVeafUHTBfPe3+EwVkqf7mQO+ywiZaFee6q2uAegSUpMM8pI/lY8QOcamIkfe2D\nswmtt8mjMjAwMB0GA1UdDgQWBBR7XrgfMSEHZfTWHphp9kYkRp0n+jAPBgNVHRMB\nAf8EBTADAQH/MAoGCCqGSM49BAMCA4GMADCBiAJCAfmu9hma677UvyLzh2elHix7\n1U8BSEh/hoj4eQGatfV7ZTpd9rEj+8v3uMoxzbxNVPZuvFOZeThuBPg5B5Bp8MJf\nAkIAz5bc0s9mLD0CdIfi3pEtm2/UIB/ivm8xrGLseKeSHnTc0tDRcgnssSinX26n\nbDbCRUVmlPaj7wxPlaeESmyVZ6M=\n-----END CERTIFICATE-----\n",
        sig_ok: "MIGIAkIA+T1KkWoLvrhLTxqwvq5jVBqHrm+pe9xwAB0uGlvDav5g5k9QtpW4ipvgvRmEai6qOaMoVjzyySC0gm6yveHX7hQCQgCMC6hb1V6gxn3xPQ0B/QUbbkFJnMBw4irxP3wnCAgo5HVK0/koch3Vo43jcBLH6JjTeCzCDm989n/oIPai+BlVrQ==",
        sig_bad: &[
            (
                "sha384",
                "MIGHAkF36UqSIo1QxBzwcfIxt2m2dEdu/CfwNLQioT5xv+R8gqyxhpqCjRt0xYAnknagnwr7j3aaJ+DtExscgb3hpmXXCQJCAaWuuNccVbjljkCt1Tk8pRqfPS0pIguECwrjUDyn/20aywGLhajoH80KDiTyItfsP/jRorgE+z6jy+EkgW6J9BmU",
            ),
            (
                "p1363",
                "AZO0oAbamFnH/R8A1sy4AkNaOaHuQ3hcZjHINrfIlrMie3fQ8wpac2wyC++4hAR5uoi0kJpoquYPDhVSl16fPVbTAO2ljzbXS22QPUCRLXgfix6xweA9+CwoRRv7tpQy+danP5HO7tV2nxcRUD5DemzkFRZg31lrcEm5RBF2+TA0yQpt",
            ),
        ],
    },
    Vec1 {
        name: "ed448",
        key_type: "ed448",
        cert_pem: "-----BEGIN CERTIFICATE-----\nMIIBcjCB86ADAgECAhQIJDhWiN5ExGE8qC4XUcO3Pz2L/DAFBgMrZXEwGTEXMBUG\nA1UEAwwOQW5iaWV0ZXIgZWQ0NDgwIBcNMjYxMjEzMTEzODUzWhgPMjEyNjExMTkx\nMTM4NTNaMBkxFzAVBgNVBAMMDkFuYmlldGVyIGVkNDQ4MEMwBQYDK2VxAzoA/8up\nn15rJSi6Xh3gKMWq7t4pjEMKst/29zcQo/bdwp9Mx2tDne8gIg2UoW4IhKlmoWyQ\nUYCKH9SAozIwMDAdBgNVHQ4EFgQUd+bAbphOhDAIA0o1QLaLGmc3u5MwDwYDVR0T\nAQH/BAUwAwEB/zAFBgMrZXEDcwAK6GFiakpYjkERAzOUqhp8QlU/ZYLJxpt/Hrvj\nMeRDrR5FSyL5afmPqmjzngrTQGS70ivdGj2GtYDydAq0qIdqSNpm+yBdRQFj6/XD\ni9bd1TT0CE/dXLbgSCZen68Jy35Hh+d7neJYvbUS9PrKnH81JgA=\n-----END CERTIFICATE-----\n",
        sig_ok: "Q+G/Bm9DtUDICivn1Y66JyUOh/G3GwbZ7f12epLuSmv+KNNxbpPA5jRZzk5uxqAA4tSpfNdKq+uAIVP1F0mcQ9PMJHbU3P+aMBZWV8Cj5AWYhlApvU8fgTLK2WTTRijd/HCS1jRuY1HxC1n/wCJVKToA",
        sig_bad: &[],
    },
];
