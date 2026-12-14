use super::*;

impl DetailView {
    pub(super) fn render_certificates(
        &self,
        certificates: &Result<Vec<CertificateInfo>, String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_certificate_bundle("TLS Certificate", certificates, false, cx)
    }

    pub(super) fn render_certificate_bundle(
        &self,
        title: &'static str,
        certificates: &Result<Vec<CertificateInfo>, String>,
        ca_bundle: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match certificates {
            Err(error) => v_flex()
                .gap_1()
                .child(self.heading(title, cx))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().tone(Tone::Critical))
                        .child(copyable_text("tls-error", error.clone())),
                )
                .into_any_element(),
            Ok(certificates) => v_flex()
                .w_full()
                .gap_4()
                .children(certificates.iter().enumerate().map(|(index, certificate)| {
                    self.render_certificate(index, certificate, ca_bundle, cx)
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(crate::i18n::text(
                            "Expiry checks time only; issuer trust and hostname are not verified.",
                        )),
                )
                .into_any_element(),
        }
    }

    fn render_certificate(
        &self,
        index: usize,
        certificate: &CertificateInfo,
        ca_bundle: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = x509_parser::time::ASN1Time::now().timestamp();
        let expired = now >= certificate.not_after_unix;
        let pending = now < certificate.not_before_unix;
        let tone = if expired {
            Tone::Critical
        } else if pending {
            Tone::Progressing
        } else {
            Tone::Healthy
        };
        let title = if ca_bundle {
            crate::i18n::message(
                "messages.ca_certificate",
                &[("value0", (index + 1).to_string())],
            )
            .to_string()
        } else if index == 0 {
            "Leaf certificate".to_string()
        } else {
            crate::i18n::message(
                "messages.chain_certificate",
                &[("value0", (index + 1).to_string())],
            )
            .to_string()
        };

        v_flex()
            .id(("certificate", index))
            .w_full()
            .gap_3()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(crate::i18n::text(title)),
                    )
                    .child(div().text_xs().text_color(cx.theme().tone(tone)).child(
                        SelectableText::new("validity", certificate.validity_at(now)),
                    )),
            )
            .child(self.section(
                "Identity",
                vec![
                    ("Common name", certificate.common_name.clone()),
                    ("Subject", Some(certificate.subject.clone())),
                    ("Issuer", Some(certificate.issuer.clone())),
                    ("Serial", Some(certificate.serial.clone())),
                    ("Version", Some(format!("X.509 v{}", certificate.version))),
                ],
                cx,
            ))
            .child(self.section(
                "Validity",
                vec![
                    ("Not before", Some(certificate.not_before.clone())),
                    ("Not after", Some(certificate.not_after.clone())),
                ],
                cx,
            ))
            .child(self.section(
                "Algorithms",
                vec![
                    ("Signature", Some(certificate.signature_algorithm.clone())),
                    ("Public key", Some(certificate.public_key_algorithm.clone())),
                    (
                        "Key size",
                        certificate.public_key_bits.map(|bits| {
                            crate::i18n::message(
                                "messages.bits_bits",
                                &[("bits", (bits).to_string())],
                            )
                            .to_string()
                        }),
                    ),
                ],
                cx,
            ))
            .child(
                self.disclosure(
                    crate::i18n::message(
                        "messages.extensions",
                        &[("value0", (certificate.extensions.len()).to_string())],
                    )
                    .as_ref(),
                    &format!("certificate:{index}:extensions"),
                    v_flex().w_full().gap_3().children(
                        certificate
                            .extensions
                            .iter()
                            .enumerate()
                            .map(|(index, extension)| {
                                v_flex()
                                    .id(("extension", index))
                                    .w_full()
                                    .gap_1()
                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(
                                        SelectableText::new(
                                            "name",
                                            if extension.critical {
                                                crate::i18n::message(
                                                    "messages.critical",
                                                    &[("value0", (extension.name).to_string())],
                                                )
                                                .to_string()
                                            } else {
                                                extension.name.clone()
                                            },
                                        ),
                                    ))
                                    .child(div().text_xs().child(SelectableText::new(
                                        "details",
                                        extension.details.clone(),
                                    )))
                            }),
                    ),
                    false,
                    cx,
                ),
            )
            .child(
                self.disclosure(
                    "Public key & fingerprint",
                    &format!("certificate:{index}:key"),
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(self.field_rows(
                            &[
                                ("Key details".into(), certificate.public_key_details.clone()),
                                (
                                    "Cert SHA-256".into(),
                                    Some(certificate.sha256_fingerprint.clone()),
                                ),
                            ],
                            cx,
                        ))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p_2()
                                .rounded_md()
                                .bg(cx.theme().muted.opacity(0.5))
                                .font_family("monospace")
                                .text_xs()
                                .child(SelectableText::new(
                                    "public-key-pem",
                                    certificate.public_key_pem.clone(),
                                )),
                        ),
                    false,
                    cx,
                ),
            )
            .into_any_element()
    }
}
