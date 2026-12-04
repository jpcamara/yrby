class PagesController < ApplicationController
  before_action :cache_page

  def index; end

  def lexxy; end

  # In production the proxy sends /laravel to a Laravel Rust app, which
  # renders the page from site/laravel/views ("The Laravel page" in the
  # README). A request only gets here where that app isn't in front: in
  # development, or if the proxy's routes are ever removed.
  def laravel; end

  private

  def cache_page
    expires_in Limits::DOCS_MAX_AGE.seconds,
               public: true,
               stale_while_revalidate: Limits::DOCS_STALE_WHILE_REVALIDATE.seconds
  end
end
