#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()
}

fn email<'a>(subject: &'a str, text: &'a str) -> EmailToRead<'a> {
    EmailToRead {
        subject,
        from_address: "auto-confirm@amazon.com",
        text,
        date: day(),
    }
}

fn wire(kind: &str, order: Option<&str>, amount: Option<&str>) -> WireAmazonEmail {
    WireAmazonEmail {
        kind: kind.to_owned(),
        order_number: order.map(str::to_owned),
        amount: amount.map(str::to_owned),
        note: None,
    }
}

const ORDER_TEXT: &str =
    "Thanks for your order.\nOrder #112-1234567-7654321\nOrder Total: $1,048.20";

#[test]
fn a_verified_order_keeps_its_number_total_and_the_email_date() {
    let e = email("Your Amazon.com order", ORDER_TEXT);
    let read = verify(
        &wire("order", Some("112-1234567-7654321"), Some("1048.20")),
        &e,
    );
    assert_eq!(
        read,
        AmazonEmail::Order {
            order_number: "112-1234567-7654321".into(),
            date: day(),
            total: Money::from_minor(104_820),
        }
    );
}

#[test]
fn a_comma_grouped_amount_is_accepted() {
    let e = email("Your Amazon.com order", ORDER_TEXT);
    let read = verify(
        &wire("order", Some("112-1234567-7654321"), Some("$1,048.20")),
        &e,
    );
    assert!(
        matches!(read, AmazonEmail::Order { total, .. } if total == Money::from_minor(104_820))
    );
}

#[test]
fn an_amount_the_email_does_not_show_is_refused() {
    let e = email("Your Amazon.com order", ORDER_TEXT);
    let read = verify(
        &wire("order", Some("112-1234567-7654321"), Some("1048.00")),
        &e,
    );
    let AmazonEmail::Unreadable {
        reason,
        order_like,
        order_number,
        suggested_amount,
    } = read
    else {
        panic!("a made-up total must never pass");
    };
    assert!(reason.contains("not written in the email"));
    assert!(order_like);
    assert_eq!(order_number.as_deref(), Some("112-1234567-7654321"));
    assert_eq!(suggested_amount, Some(Money::from_minor(104_800)));
}

#[test]
fn an_order_number_the_email_does_not_show_is_refused() {
    let e = email("Your Amazon.com order", ORDER_TEXT);
    for bad in ["112-1234567-0000000", "not-a-number", "112-123-456"] {
        let read = verify(&wire("order", Some(bad), Some("1048.20")), &e);
        assert!(
            matches!(read, AmazonEmail::Unreadable { .. }),
            "{bad} must be refused"
        );
    }
}

#[test]
fn an_order_without_a_total_is_a_review_item() {
    let e = email("Your Amazon.com order", "Order #112-1234567-7654321");
    let read = verify(&wire("order", Some("112-1234567-7654321"), None), &e);
    let AmazonEmail::Unreadable {
        reason,
        order_like,
        order_number,
        suggested_amount,
    } = read
    else {
        panic!("expected a review item");
    };
    assert!(reason.contains("no order total"));
    assert!(order_like);
    assert_eq!(order_number.as_deref(), Some("112-1234567-7654321"));
    assert_eq!(suggested_amount, None);
}

#[test]
fn shipments_are_recorded_and_never_sent_to_review() {
    let e = email(
        "Shipped: \"USB-C cable\"",
        "Your package is on the way. Order #112-1234567-7654321 Total $9.99",
    );
    assert_eq!(
        verify(
            &wire("shipment", Some("112-1234567-7654321"), Some("9.99")),
            &e
        ),
        AmazonEmail::Shipment {
            order_number: Some("112-1234567-7654321".into()),
            date: day(),
        }
    );
    // A number or amount the email does not show is dropped, not reviewed.
    assert_eq!(
        verify(
            &wire("shipment", Some("112-0000000-0000000"), Some("1.00")),
            &e
        ),
        AmazonEmail::Shipment {
            order_number: None,
            date: day(),
        }
    );
}

#[test]
fn refunds_and_cancellations_keep_an_optional_amount() {
    let e = email(
        "Your refund",
        "Refund total: $19.99 for order 112-1234567-7654321",
    );
    assert_eq!(
        verify(
            &wire("refund", Some("112-1234567-7654321"), Some("19.99")),
            &e
        ),
        AmazonEmail::Refund {
            order_number: Some("112-1234567-7654321".into()),
            date: day(),
            amount: Some(Money::from_minor(1_999)),
            to_amazon_balance: false,
        }
    );
    assert_eq!(
        verify(&wire("cancellation", None, None), &e),
        AmazonEmail::Cancellation {
            order_number: None,
            date: day(),
            amount: None,
        }
    );
}

#[test]
fn anything_else_is_a_review_item_with_the_models_note() {
    let e = email("Deals for you", "Shop now");
    let mut w = wire("other", None, None);
    w.note = Some("A marketing email.".into());
    let AmazonEmail::Unreadable {
        reason,
        order_like,
        suggested_amount,
        ..
    } = verify(&w, &e)
    else {
        panic!("expected a review item");
    };
    assert!(reason.contains("Deals for you") && reason.contains("A marketing email."));
    assert!(!order_like);
    assert_eq!(suggested_amount, None);
}

#[test]
fn gmails_forwarding_confirmation_is_recognised_with_its_code() {
    let e = EmailToRead {
        subject: "(#123) Gmail Forwarding Confirmation - Receive Mail from someone",
        from_address: "forwarding-noreply@google.com",
        text: "To allow forwarding, click the link below:\n\
               https://mail-settings.google.com/mail/vf-%5BABC%5D-def123 \n\
               Confirmation code: 987654321\n\
               Not you? https://example.test/phish",
        date: day(),
    };
    assert_eq!(
        forwarding_confirmation(&e),
        Some(AmazonEmail::ForwardingConfirmation {
            code: Some("987654321".into()),
            link: Some("https://mail-settings.google.com/mail/vf-%5BABC%5D-def123".into()),
        })
    );
    assert_eq!(read_offline(&e), forwarding_confirmation(&e).unwrap());
    assert_eq!(forwarding_confirmation(&email("x", "y")), None);
}

#[test]
fn the_offline_reader_handles_an_order_and_a_shipment() {
    let order = read_offline(&email("Your Amazon.com order of USB cable", ORDER_TEXT));
    assert_eq!(
        order,
        AmazonEmail::Order {
            order_number: "112-1234567-7654321".into(),
            date: day(),
            total: Money::from_minor(104_820),
        }
    );
    let ship = read_offline(&email(
        "Shipped: USB cable",
        "Order #112-1234567-7654321 has shipped",
    ));
    assert!(matches!(ship, AmazonEmail::Shipment { .. }));
}

// Real layouts from December 2026 (forwarded by the owner), trimmed, with the
// name, address and links removed. Amazon puts an invisible right-to-left
// mark (U+202B) before each order number, and repeats it per package.
const REAL_ORDER: &str = "Zachary, thanks for your order!\n[Completed]\nOrdered\n[Pending]\nShipped\n\
Arriving Thursday\n2 items: 1 Personal Care, 1 Household Supplies\nOrder # \u{202b}111-3731461-5739438\n\
View or edit order\nArriving Monday\n1 item: Networking Products\nOrder # \u{202b}111-3731461-5739438\n\
Grand Total:    $152.90\n\
If you've used rewards points as payment, these have been deducted from your rewards points balance.";

// The shipment shows one order number, links its tracking to another, and a
// "Total" that matches neither order.
const REAL_SHIPMENT: &str = "your Black Friday Deals package is on the way!\n[Completed]\nOrdered\n\
[Completed]\nShipped\nArriving tomorrow\n3 items: 1 Networking Products, 2 Skin Care\n\
Order # \u{202b}111-5294003-3377818\nTrack package <https://www.amazon.com/progress-tracker/package?orderId=111-3731461-5739438>\n\
Total   $167.00";

const REAL_DELIVERY: &str = "your Black Friday Deals package is here!\nDelivered today\n\
3 items: 1 Networking Products, 2 Skin Care\nOrder # \u{202b}111-5294003-3377818\n\
Track package <https://www.amazon.com/progress-tracker/package?orderId=112-9839005-0489817>";

#[test]
fn a_real_order_email_reads_as_its_grand_total() {
    let e = email(
        "Ordered 3 items: Networking Products, Personal Care, and more",
        REAL_ORDER,
    );
    let expected = AmazonEmail::Order {
        order_number: "111-3731461-5739438".into(),
        date: day(),
        total: Money::from_minor(15_290),
    };
    assert_eq!(read_offline(&e), expected);
    // What Gemini is asked to return for it, checked the same way.
    assert_eq!(
        verify(
            &wire("order", Some("111-3731461-5739438"), Some("152.90")),
            &e
        ),
        expected
    );
}

#[test]
fn real_shipment_and_delivery_emails_are_shipments() {
    for (subject, text) in [
        (
            "Shipped 3 items: Networking Products, Skin Care",
            REAL_SHIPMENT,
        ),
        (
            "Delivered 3 items: Networking Products, Skin Care",
            REAL_DELIVERY,
        ),
    ] {
        let read = read_offline(&email(subject, text));
        assert!(
            matches!(read, AmazonEmail::Shipment { .. }),
            "{subject}: {read:?}"
        );
    }
}

// A real refund email (May 2026), trimmed, with the name and links removed.
// The refund went to the Amazon account balance, and "subtotal" comes before
// the real "Total refund".
const REAL_REFUND: &str = "Hello,\nYour refund was issued.\nYour refund is on the way.\n\
$145.42 will be credited to your Amazon account balance by May 5.\nView refund summary\n\
Return summary\nRefund subtotal\t$152.41\nReturn shipping\t-$6.99\nTotal refund\t$145.42\n\
Refund method\n$145.42 to your Amazon account balance\nItem(s) in your return request\n\
Commercial Salad Spinner\nQuantity: 1\nOrder # 112-6923629-8424244";

#[test]
fn a_real_refund_reads_as_its_total_refund_to_the_amazon_balance() {
    let e = email("Your refund was issued", REAL_REFUND);
    let expected = AmazonEmail::Refund {
        order_number: Some("112-6923629-8424244".into()),
        date: day(),
        amount: Some(Money::from_minor(14_542)),
        to_amazon_balance: true,
    };
    assert_eq!(read_offline(&e), expected);
    assert_eq!(
        verify(
            &wire("refund", Some("112-6923629-8424244"), Some("145.42")),
            &e
        ),
        expected
    );
}

#[test]
fn a_refund_to_the_card_is_not_marked_as_balance() {
    let e = email(
        "Your refund was issued",
        "Total refund $19.99\nRefund method: Prime Store Card ending in 0000",
    );
    assert!(matches!(
        read_offline(&e),
        AmazonEmail::Refund {
            to_amazon_balance: false,
            amount: Some(_),
            ..
        }
    ));
}

#[test]
fn plain_text_usd_grand_total_reads_and_verifies() {
    let body =
        "Thanks for your order!\r\nOrder # 114-1234567-7654321\r\nGrand Total:\r\n48.20 USD\r\n";
    let e = email("Ordered: \"USB-C Hub\"", body);
    let expected = AmazonEmail::Order {
        order_number: "114-1234567-7654321".into(),
        date: day(),
        total: Money::from_minor(4_820),
    };
    assert_eq!(
        verify(
            &wire("order", Some("114-1234567-7654321"), Some("48.20")),
            &e
        ),
        expected
    );
    assert_eq!(read_offline(&e), expected);
    // A different amount in the same layout is still refused.
    assert!(matches!(
        verify(
            &wire("order", Some("114-1234567-7654321"), Some("48.00")),
            &e
        ),
        AmazonEmail::Unreadable { .. }
    ));
}

#[test]
fn html_superscript_cents_reads_and_verifies() {
    let html = "<html><body>Order #114-2222222-3333333<br>Grand Total: <span>$12<sup>34</sup></span></body></html>";
    let text = crate::inbound::html::html_to_text(html);
    let e = email("Ordered: \"Widget\"", &text);
    let expected = AmazonEmail::Order {
        order_number: "114-2222222-3333333".into(),
        date: day(),
        total: Money::from_minor(1_234),
    };
    assert_eq!(
        verify(
            &wire("order", Some("114-2222222-3333333"), Some("12.34")),
            &e
        ),
        expected
    );
    assert_eq!(read_offline(&e), expected);
    // A different amount in the same split-cents layout is still refused.
    assert!(matches!(
        verify(
            &wire("order", Some("114-2222222-3333333"), Some("12.35")),
            &e
        ),
        AmazonEmail::Unreadable { .. }
    ));
}
