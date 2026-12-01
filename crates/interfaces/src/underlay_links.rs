use amafu_domain::kinds::node::UnderlayReport;

pub trait UnderlayLinks: Send + Sync {
    fn report(&self) -> Option<UnderlayReport>;
}
