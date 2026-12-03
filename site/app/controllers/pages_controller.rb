class PagesController < ApplicationController
  before_action :cache_page

  # The Laravel page shows a Laravel Rust app in a frame. That app is served
  # from this origin, under /laravel/live, by the proxy in front of both (see
  # "The Laravel demo" in site/README.md), so only this page may hold a
  # frame, and only one from here.
  content_security_policy(only: :laravel) do |policy|
    policy.frame_src :self
  end

  def index; end

  def lexxy; end

  def laravel; end

  private

  def cache_page
    expires_in Limits::DOCS_MAX_AGE.seconds,
               public: true,
               stale_while_revalidate: Limits::DOCS_STALE_WHILE_REVALIDATE.seconds
  end
end
