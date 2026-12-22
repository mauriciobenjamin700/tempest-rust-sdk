//! Notification topics Mercado Pago sends to a `notification_url`.

use crate::locations::str_enum;

str_enum! {
    /// A notification topic, as Mercado Pago names it: `MercadoPagoEventEnum`.
    ///
    /// The provider documents more topics than these. One that is not listed
    /// reaches the caller as [`Unknown`](Self::Unknown), with its text kept in
    /// [`MercadoPagoWebhookEvent::topic`](super::MercadoPagoWebhookEvent::topic).
    MercadoPagoEventEnum {
        /// `payment`: a payment was created or changed state.
        Payment => "payment",
        /// `merchant_order`: a merchant order changed.
        MerchantOrder => "merchant_order",
        /// `point_integration_wh`: an in-person (Point) terminal event.
        PointIntegration => "point_integration_wh",
        /// `order`: an order of the Orders API was created or changed state;
        /// the `action` in the body says which.
        Order => "order",
        /// `unknown`: a topic this SDK version does not name. The delivery is
        /// still verified and still reaches the caller.
        Unknown => "unknown",
    }
}
