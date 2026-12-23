//! The Mercado Pago Pix adapter, over the simulated Orders API, under the
//! suite every provider answers.
#![cfg(all(feature = "mercado-pago", feature = "testing"))]

mod pix_conformance;

use std::num::NonZeroU32;
use std::sync::Arc;

use pix_conformance::{Stage, conforms};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoOrderDelivery, MercadoPagoPixProvider, MercadoPagoProviderOptions,
};
use tempest_rust_sdk::integrations::payment::mercado_pago::parse_notification;
use tempest_rust_sdk::integrations::payment::{
    PaymentStatusEnum, PixPaymentEvent, PixRefundProvider, PixWebhookProvider,
};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::testing::fakes::{FakeMercadoPagoOrdersApi, FakeOrdersSnapshot};

struct MercadoPagoStage {
    api: FakeMercadoPagoOrdersApi,
    provider: MercadoPagoPixProvider,
}

impl MercadoPagoStage {
    fn start() -> Self {
        let api: FakeMercadoPagoOrdersApi = FakeMercadoPagoOrdersApi::default();
        let http: HttpClient = api.http_client_with(HttpClientOptions {
            retry_policy: RetryPolicy {
                max_attempts: NonZeroU32::MIN,
                ..RetryPolicy::default()
            },
            ..HttpClientOptions::default()
        });
        let provider: MercadoPagoPixProvider =
            MercadoPagoPixProvider::new(http, MercadoPagoProviderOptions::default());
        Self { api, provider }
    }
}

impl Stage for MercadoPagoStage {
    const SAME_REQUEST_ONLY: bool = true;

    fn provider(&self) -> Arc<dyn PixRefundProvider> {
        Arc::new(self.provider.clone())
    }

    fn reach(&self, charge_id: &str, status: PaymentStatusEnum) -> PixPaymentEvent {
        match status {
            PaymentStatusEnum::Paid => {
                self.api.pay(charge_id).expect("paid");
            }
            PaymentStatusEnum::Expired => {
                self.api.expire(charge_id).expect("expired");
            }
            _ => {
                let mut state: FakeOrdersSnapshot = self.api.snapshot();
                let order: &mut Map<String, Value> =
                    state.orders.get_mut(charge_id).expect("an order");
                order.insert("status".to_owned(), "under_review".into());
                self.api.restore(state);
            }
        }
        let body: Value = json!({
            "type": "order", "action": "order.updated", "data": {"id": charge_id},
        });
        self.provider
            .parse_webhook(&MercadoPagoOrderDelivery {
                notification: parse_notification(charge_id, "", body.to_string().into()),
                order: self.api.order(charge_id),
            })
            .expect("an event")
    }

    fn applied(&self, charge_id: &str) -> usize {
        self.api.order(charge_id).expect("an order")["transactions"]["refunds"]
            .as_array()
            .map_or(0, Vec::len)
    }

    fn lose_next_refund_answer(&self) {
        self.api.lose_next_answer();
    }
}

#[tokio::test]
async fn the_mercado_pago_adapter_conforms() {
    conforms(async || MercadoPagoStage::start()).await;
}
