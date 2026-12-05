//! The Redis client as the attempt throttle's backend, as Python passes
//! `redis.asyncio.Redis` to `AttemptThrottle`.

use crate::core::{BoxError, BoxFuture};
use crate::throttle::ThrottleBackend;

use super::manager::RedisClient;

impl ThrottleBackend for RedisClient {
    fn incr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        Box::pin(async move { Ok(self.query(redis::cmd("INCR").arg(name)).await?) })
    }

    fn expire<'a>(&'a self, name: &'a str, seconds: u64) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.query::<i64>(redis::cmd("EXPIRE").arg(name).arg(seconds))
                .await?;
            Ok(())
        })
    }

    fn ttl<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64, BoxError>> {
        Box::pin(async move { Ok(self.query(redis::cmd("TTL").arg(name)).await?) })
    }

    fn get<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async move { Ok(self.query(redis::cmd("GET").arg(name)).await?) })
    }

    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.query::<i64>(redis::cmd("DEL").arg(name)).await?;
            Ok(())
        })
    }

    fn decr<'a>(&'a self, name: &'a str) -> Option<BoxFuture<'a, Result<i64, BoxError>>> {
        Some(Box::pin(async move {
            Ok(self.query(redis::cmd("DECR").arg(name)).await?)
        }))
    }
}
